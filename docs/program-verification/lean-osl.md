# Lean Semantics and OSL Verification Design for Flurry

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/program-verification/lean-osl.md)

The [buildable Lean research model](../../formal/README.md) formalizes a core fragment of Flurry's verification design to answer four foundational questions:

1. **Outcome reachability**: Which exits can a single execution deliver?
2. **State, cleanup, and trace effects**: For each exit, what exit heap, resource cleanup actions, and observable event trace does it produce?
3. **Gradual evidence**: When static proof is incomplete, which preconditions can be soundly discharged through dynamic checks—and under what soundness obligations?
4. **Asymptotic cost**: As input size grows, how does worst-case execution cost scale, and how do different check plans compare?

The model targets the concrete **host pipeline IIR** described in the [Verification Vision](design-vision.md). At this stage, Lean inputs are hand-written commands; the model is not wired into `luna`, and it does not modify the language rules of `safe`, `verified`, or `assumes`. Every theorem stated below is quantified strictly over the formalized fragment.

---

## 1. From Concrete Instance to Observable Behavior

The [operational interpreter](../../formal/Flurry/Semantics.lean) evaluates a typed command `Cmd α` starting from an entry heap. Each resulting **observation** consists of three components: an exit outcome, an exit heap, and an ordered event trace.

- **Finite nondeterminism as sets via lists**: The interpreter enumerates finite external choices in a list, and the program logic inspects only list membership (`∈`). Duplicate list entries carry no probabilistic weight.
- **Progress without claiming general termination**: Theorem `progress` proves that every command yields at least one observation. Because finite unrolling relies on Lean's structural termination, this model does **not** claim termination for arbitrary Flurry loops.

### Host IIR Correspondence Table

| [Host IIR](../../compiler/fcu_iir/src/unit.rs) Construct | Lean Model Representation | Applicability Conditions & Modeling Boundaries |
| --- | --- | --- |
| `Let`, `Block`, `If`, `Match` | `ret`, `bind`, and Lean branches | Types and dispatch are already resolved. Known conditions execute only the selected branch; `choice` separately models external nondeterminism |
| `ReadPtr`, `WritePtr`, resource termination | `inspect`, `change`, `kill` | Logical slots have already undergone layout and alias normalization. Values are mathematical natural numbers |
| `OptionalPresent`, `OptionalAbsent` | Nestable `OptionalValue α` | Outer absence and inner absence remain distinguishable |
| `ErrorWrap`, `ErrorElim` | `Fallible E α` is a delivered value; `propagate` or `handleError` eliminates it explicitly | `E` is supplied by the concrete instance; residual error sub-rows and payload adaptation are not yet modeled |
| `CleanupScope`, `DropCall` | `scope` executes still-live cleanup commands in reverse order, including along error-delivery paths | Assumes actual remaining cleanup obligations are already given; does not infer move flags, partial initialization, or user `Drop` glue |
| Direct passing | `install` evaluates the provider branch once and passes the resulting scalar to the body | Covers copyable scalars only; does not grant copying capability for arbitrary affine resources |
| `RuntimeCheck`, `AbortOom` | Named check failure and abort both terminate normal continuation | Does not fabricate normal cleanup edges for traps; target-specific trap/cleanup policies require separate correspondence |

### Exit Taxonomy and `Safe`

The model draws a strict line between recoverable values, explicit failures, and memory unsafety:

- **Error delivery** is an ordinary matchable value (`Fallible E α`) that participates in `handleError` and reverse-order cleanup.
- **Memory violation (`fault`)** immediately invalidates the contract.
- **Named check failure** and **abort** are distinct observable exits that halt normal execution.
- **`Safe` excludes only `fault` (illegal memory access)**. It does **not** automatically rule out aborts or named check failures. Any interface promising never to abort or never to trigger a runtime check failure must explicitly exclude those exits in its postcondition.

---

## 2. Two Compositions, Two Distinct Proof Obligations

A central design property of the model is the separation between **spatial composition on a single heap** and **outcome composition across the full observation set of an entry heap**.

### 2.1 Spatial Assertions on a Single Heap

[Spatial assertions](../../formal/Flurry/Heap.lean) describe permission ownership over **one heap**:

- Each logical slot holds one of three permission states: **none**, **half read permission**, or **full permission**.
- Combining two half permissions succeeds if and only if both halves agree on **generation**, **content version**, and **stored value**.
- Writing (`change`) requires **full permission**, preserves the slot's generation, and increments its content version.
- Termination (`kill`) revokes permission on that slot. A pointer carrying an older generation can never borrow permissions belonging to a newer generation. Allocation and slot-reuse primitives are not yet included in this fragment.

The separating conjunction `P ∗ R` requires exhibiting a concrete, per-slot mergeable heap split:

- Because ordinary Flurry pointers (`*T`) allow sequential aliasing, two pointer parameters alone never imply two separate ownerships.
- With fractional permissions, two shared read assertions may refer to the same logical slot.
- Source-level non-overlapping `separated` guarantees still require independent range or layout evidence.
- Beyond-two-way fractional splits, containment subtrees, dependency edges, and `LayoutStable` are deferred to a more complete spatial model.

### 2.2 Outcome Assertions over Observation Sets

[Outcome assertions](../../formal/Flurry/Logic.lean) quantify over **the entire set of reachable observations `X`** produced from a single entry heap, adopting the finite-nondeterminism instance of [Outcome Logic](https://arxiv.org/abs/2303.03111) together with the local-reasoning principles of [Outcome Separation Logic](https://arxiv.org/abs/2305.04842):

- `must p`: Every observation in `X` satisfies predicate `p` (universal coverage).
- `may p`: At least one observation in `X` satisfies predicate `p` (reachability witness).
- `atom p`: Combines non-emptiness with universal guarantee (`must p` and `may p`).
- `Φ ⊕ₒ Ψ`: `X` is the union of two subsets—one satisfying `Φ` and one satisfying `Ψ`—with overlap permitted.
- **`split_atoms`**: Proves that `atom p ⊕ₒ atom q` is equivalent to universal coverage `must (p ∨ q)` combined with both reachability witnesses `may p` and `may q`. Consequently, for an interface that *permits* failure without guaranteeing that failure is actually reachable, the specification should state coverage only (`must`), not a forced witness (`may`).
- **`Triple P c Φ` and `Contract`**: `Triple P c Φ` proves that for every entry heap satisfying `P`, command `c` produces no `fault` and its observation set satisfies `Φ`. `Contract` additionally uses the same entry snapshot to select the first matching effect upper bound and checks every event in the trace against that bound. Effect upper bounds constrain *which* events may occur, not their order; ordering properties are proved separately in the postcondition. Whenever a symbolic condition is unknown, all feasible branches must be retained.

### 2.3 Locality and the Frame Rule

[Locality](../../formal/Flurry/Locality.lean) is proved by structural induction on commands:

- Reads require consistent current slot content; writes and kills require the frame heap to hold no permission at the target slot.
- In sequential composition, any prefix `fault` stops execution immediately, so safety of the whole sequence implies safety of the prefix; every non-faulting prefix observation then invokes the induction hypothesis on the continuation.
- Together, this yields a bidirectional correspondence: adjoining a compatible frame heap `R` neither loses existing exits nor introduces new exits, preserves the exit outcome and exact event trace of every paired observation, and carries the untouched frame `R` into the exit heap.

From locality follows the **Frame Rule**:

```text
Triple P c Φ
─────────────────────────────────────
Triple (P ∗ R) c (framed R Φ)
```

Furthermore, `frame_split` preserves reachability witnesses on both sides of an outcome split (`⊕ₒ`).

> [!IMPORTANT]
> Illegal memory accesses (`fault`) are **not** local: reading from an empty heap faults, whereas adding a readable frame resource causes the same command to succeed. The Frame Rule therefore **cannot** be applied without first establishing the safety premise (`Triple P c Φ`).

### 2.4 Case Study: Descriptor Update (`Examples.lean`)

The [descriptor update case study](../../formal/Flurry/Examples.lean) models a preparation phase with exactly two reachable outcomes:

- On preparation success, the command writes the updated value.
- On preparation failure, the command preserves the original value, version, and permissions intact.
- When the default allocator identity is selected, internal out-of-memory converts into an abort exit.

This mirrors the delivery branch of [`std.mem`'s allocator contract](../../library/std/mem/allocator.fl) without over-generalizing to assume that arbitrary custom allocators automatically offer a strong failure guarantee.

---

## 3. Verification Conditions and Gradual Verification

### 3.1 Verification Condition Generation (`VC.lean`)

The [verification condition generator](../../formal/Flurry/VC.lean) recurses directly over commands to synthesize Lean propositions:

- External `choice` translates to conjunction (`∧`) for universal (`must`) goals and disjunction (`∨`) for witness (`may`) goals.
- Sequential composition feeds each non-stopping prefix exit into the continuation, skips the continuation along stopping exits, and concatenates event traces in execution order.
- **`vc_correct`** proves bidirectional equivalence between the generated verification condition and the interpreter's operational semantics.
- **`vc_split`** derives one universal coverage condition alongside two reachability witness conditions.

Generating VCs reduces operational reasoning to logical propositions, but the resulting propositions still require actual proof—VC generation alone does not discharge proof obligations.

### 3.2 Gradual Check Plans (`Gradual.lean`)

The [check-plan model](../../formal/Flurry/Gradual.lean) adapts [gradual verification's retention of dynamic checks](https://www.cs.cmu.edu/~jssunshi/assets/pdf/gradualC0.pdf). Given a legitimately obtained, immutable snapshot `x`, let `D` denote the path condition already established and `F` denote the fact required by an action. Static analysis yields one of three distinct statuses:

1. **Static certificate**: Proves that every state satisfying `D` also satisfies `F`.
2. **Refutation**: Exhibits a concrete counterexample satisfying `D` while violating `F`.
3. **Unknown**: Neither proved nor refuted; remains an explicit third state.

| Unresolved Obligation | Permitted Check Plan |
| --- | --- |
| `asserts` | Must be discharged by static proof (no silent dynamic fallback) |
| Ordinary `assumes` (all build modes) | Insert a synchronous check before the guarded action when a valid decider exists; report an evidence gap if no valid decider is available |
| Planned synchronous RV boundary | Requires a synchronous decider that halts on rejection or observation loss; asynchronous sampling cannot supply this evidence |

Both [checked preconditions](../resource-management/contracts-and-verification.md) and [planned synchronous RV](design-vision.md) must acquire evidence before proceeding. Any explicit external trusted assumption must be listed as a dependency of `D`. When a premise is **refuted**, the design emits the counterexample rather than masking a known violation as "unknown".

#### Decider Soundness Obligations

A runtime decider carries **two independent soundness obligations**:

- **Pass soundness**: Passing the check logically implies `F`.
- **Rejection soundness**: Definite rejection logically implies `¬F`.
- **Observation loss**: Missing or dropped monitor events produce **no** logical fact (fail-closed).

Under these obligations:

- **`gradual_sound`** proves that every evidenced plan either stops with a named check failure on the untouched original heap, or executes the verified body in a state where `F` genuinely holds.
- **`promote`** additionally requires monitor availability to prove that upgrading a dynamic check to a static certificate eliminates exactly one succeeding check event without changing semantics.
- Crucially, `F` never manufactures arbitrary spatial permissions out of thin air, and the model does not claim that side effects of predicate evaluation can be silently erased.

### 3.3 Case Study: Slice Indexing (`Slice.lean`)

The [slice case study](../../formal/Flurry/Slice.lean) deliberately separates numeric index bounds from heap read permission:

- In-bounds and out-of-bounds indices produce distinct read and named-rejection witnesses.
- When monitoring evidence is lost, no read event occurs.
- Even when the numeric bounds check passes, missing heap permission still causes verification to fail.
- Attempting to omit the bounds check on an empty slice yields an explicit counterexample demonstrating an illegal read (`fault`).

---

## 4. Asymptotic Cost and Reachable Worst Case

Gradual verification partitions static proof from dynamic checking, while asymptotic cost analysis characterizes how execution cost scales with input size. Because both share the same event-bearing interpreter, the model directly compares the runtime cost of one program under different check plans.

### 4.1 Event-Weighted Budgets and Exact Asymptotics (`Cost.lean`)

[Cost rules](../../formal/Flurry/Cost.lean) assign a non-negative integer weight `w` to each event; an observation's cost is the sum of weights along its event trace. Inspired by [asymptotic complexity specifications in separation logic](https://www.chargueraud.org/research/2018/bigo_credits/bigo_credits.pdf), this fragment accounts directly over traces without yet modeling time credits as transferable spatial resources:

- **`budget w b`**: Requires every reachable observation to incur cost at most `b`. Check failures, final aborts, and actually executed cleanups are all charged. Illegal memory accesses remain rejected by `Triple` and cannot hide behind a low event count.
- **Compositional cost laws**: Sequential composition sums upper bounds, requiring the continuation's budget only when execution can reach the continuation. Finite choice takes the maximum of its branches. Because locality preserves the entire trace, adjoining a compatible frame heap leaves the budget unchanged.
- **`WorstCase`**: For every input size `n`, requires both (a) every valid input of size `n` satisfies the upper bound `f(n)`, and (b) there exists a valid input of size `n` with a reachable observation whose cost equals `f(n)` exactly. This witness requirement rules out vacuous preconditions and artificially loose bounds. When only an upper bound is needed, `budget` suffices.
- **`BigO f g` and `Θ`**: `BigO f g` requires a positive integer constant `C` and threshold `N` such that `f(n) ≤ C · g(n)` for all `n ≥ N`. Mutual dominance defines `Θ`. Both upper-bound proofs and lower-bound witnesses must use the same size function, weight assignment, and precondition.

### 4.2 Case Study: Finding the First Zero in a Slice (`Segment.lean`, `Scan.lean`)

The [contiguous segment model](../../formal/Flurry/Segment.lean) expresses a slice via an iterated separating conjunction over logical slots, granting half read permission to each slot with existentially quantified per-slot versions:

- `segment_intro` constructs a concrete finite heap satisfying the segment assertion for any length `n`.
- `segment_live` extracts readability for every in-bounds index.

The [search program](../../formal/Flurry/Scan.lean) recurses on the remaining element count `remaining` under the loop invariant `i + remaining ≤ size`, returning immediately upon encountering `0`. Its specification proves simultaneously that all prior elements are non-zero, that reads occur in order, that the return index is exact, and that the heap is preserved.

Theorem **`erase_search`** proves that on valid inputs, the dynamically checked version and the statically bounds-proved version differ **only** by the presence or absence of succeeding bounds-check events, while preserving all failure events. This equivalence relies on both the range invariant and live slot permissions.

Charging 1 unit per read event and 1 unit per check event on a slice of length `n` (0-indexed):

| Input Case | Per-Step Dynamic Check | Statically Proved Range |
| --- | ---: | ---: |
| Empty slice (`n = 0`) | 0 | 0 |
| First zero at index `j` | `2(j + 1)` | `j + 1` |
| No zero present | `2n` | `n` |

- `worst_case` constructs an all-ones slice for every `n`, demonstrating exact reachability of the upper bound.
- `linear` proves that both versions have worst-case event count `Θ(n)`.
- `framed_scan` proves that the budget holds identically when the caller retains an additional compatible heap frame.

> [!NOTE]
> The cost model intentionally does not price pure arithmetic, branch misprediction, code generation, or cache hierarchy effects; event counts cannot be extrapolated directly into wall-clock latency or hardware speedup ratios.

---

## 5. Delivery Boundary with `luna`

The following four-stage integration plan outlines how the verification architecture connects to `luna` once the exporter and runtime monitor are implemented (neither exists in Rust yet):

1. **Clear division of responsibilities**: `safe` continues to discharge its obligations on normalized IR, while PTC supplies only type, layout, and trait-implementation evidence. Each `verified` verification unit is keyed by its concrete instance, target layout, environment delivery plan, cleanup plan, and build mode.
2. **Observation-preserving export**: Lowering from [IIR instructions](../../compiler/fcu_iir/src/unit.rs) and [affine cleanup analysis](../../compiler/fcu_verify/src/affine_cleanup.rs) must preserve source locations, `:label` tags, exact evaluation order, and every exit edge. Export soundness (observation preservation) must be established first. Any un-modeled instruction must report an explicit evidence gap—in particular, general resumable algebraic effects must never be misclassified as direct passing.
3. **Symbolic execution and trusted boundary accounting**: Symbolic execution tracks spatial assertions alongside generation- and version-indexed path facts, invalidating affected facts upon calls, overwrites, kills, and re-entry. Pure side conditions are handed to external provers; budget exhaustion leaves `unknown` with residual obligations. Any external solver result lacking a replayable proof certificate must be explicitly accounted for inside the trusted computing base.
4. **Contract-level certificate delivery and invalidation**: Static certificates, dynamic check placements, and decider proofs travel with call contracts. Post-optimization checks must confirm that every retained dynamic check still dominates its use site and that its snapshot source has not been invalidated. A delivery guarantee is issued only when all required instance certificates in the dependency closure are valid, and any upstream dependency change must invalidate stale caller certificates.

Extending this research model to full Flurry additionally requires correspondence proofs for typing and elaboration, refinement of resource and dependency graphs, loop invariants and `decreases` termination measures, bounded machine arithmetic, general algebraic effect boundaries, concurrency preservation protocols, and target lowering preservation theorems. Passing verification on the current Lean fragment does not substitute for those proofs.
