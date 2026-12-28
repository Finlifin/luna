# Matching Automata and BitVector Synthesis

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/program-synthesis/matching-automata.md)

## Overview

Scanning a byte buffer can express three superficially similar tasks that demand fundamentally different proofs and machine code:

- **Finding the next escape character** requires only the index of the first matching byte.
- **Validating UTF-8** requires carrying cross-block prefix legality state across chunk boundaries.
- **Decoding UTF-8** requires assembling scalar code points and reporting exact error positions.

All three loops can share low-level byte classification, yet they expose very different observable outputs. The guiding principle of Flurry's matching and synthesis architecture is: **first determine exactly what the caller can observe, then synthesize the minimal sound computation that satisfies those observations.**

This document analyzes the compiler implementation space for matching automata and bit-vector synthesis while strictly preserving the language semantics specified in [Pattern Matching](../control-flow/pattern-matching/index.md), [BitVector Patterns](../control-flow/pattern-matching/bitvec.md), [Enums](../type/user-defined-types/enums.md), and [BitVec Algebra and Program Synthesis](bitvec-algebra.md). The automata constructions, cost models, and block-scan plans described here are compiler implementation choices rather than extra surface-language rules. Concrete code sketches, reproduction methodology, and delivery milestones are tracked in [Proposal 0007](../proposal/0007-bitvec-and-matching-automata.md).

### Motivating Comparison: Three Byte-Scanning Tasks

| Scanning Task | Caller-Observable Output `O` | Qualifying Block-Scan Regime | Cross-Block State Carried |
|---|---|---|---|
| **Find next escape (`\`)** | First matching offset (or `end`) | Regime 1 (First Event) | None (purely local byte classification) |
| **Validate UTF-8 buffer** | `bool` validity (or earliest error start) | Regime 2 (Bounded Lookbehind, `k <= 3`) | Trailing `k` bytes or compact prefix-class summary |
| **Decode UTF-8 to code points** | Sequence of `char` payloads + exact error index | Hybrid (fast ASCII Regime 1 + scalar/grouped decode) | Output buffer cursor, partial code-point accumulator, error offset |

---

## Upper Bounds of Two Optimization Tiers

Flurry separates program synthesis into two distinct but cooperating tiers:

1. **Mechanical optimization:** Uses general-purpose algorithms, target instruction descriptions, and strictly bounded search budgets shipped with the compiler. Given the same program and target, mechanical optimization deterministically produces a correct, explainable execution plan—requiring no runtime profiling samples, external rule packages, or offline search. Mechanical optimization may employ dynamic programming, bounded enumeration, SMT solvers, and SIMD vectorization.
2. **Posterior superoptimization:** Uses observed program hot spots, concrete microarchitectural behavior, and recorded counterexamples to discover equivalent decompositions missed by default heuristics, distilling verified winners into reusable, machine-checkable rule packages. Profiling samples guide candidate discovery and cost ranking, while **only formally proved preconditions** may narrow the legal input domain. Once a posterior rule proves broadly useful and clean, it can graduate into the mechanical tier.

| Problem Domain | What Mechanical Optimization Achieves | What Posterior Search Adds | What Optimality Can Actually Be Proved |
|---|---|---|---|
| **Fixed slicing, concatenation, constants, and bit replication** | Tracks exact bit provenance for every output bit, coalesces adjacent runs, and recognizes byte swaps, rotations, extractions, and scatters. | Jointly optimizes load ordering, bit-permutation networks, constant materialization, and multi-output subexpression sharing. | Optimality is provable only within a fixed instruction grammar and cost model after exhausting every cheaper candidate. |
| **Byte classification and finite matching** | Exhaustively partitions all 256 byte values by required observable result; emits range checks, comparisons, bitsets, lookup tables, or shared decision DAGs. | Searches joint multi-class encodings, split lookup tables (e.g., nibble tables), test ordering, and hot/cold code layout. | Minimum table size can be solved exactly for a fixed template; minimal table size, fewest comparisons, and smallest machine code are distinct objectives. |
| **Read-only contiguous scanning** | Identifies monotonic cursor advance, first-event stops, bounded lookbehind windows, or composable cross-block state transfers; emits scalar, SWAR (word-at-a-time), and SIMD block plans. | Jointly chooses block width, unroll factor, cross-block state encoding, multi-scan fusion, and fast/slow failure recovery. | Finite recognizers admit minimal state count; actual wall-clock throughput still depends on memory hierarchy, branch prediction, and input distribution. |
| **Numbers, variable-length outputs, and resource-bearing parsing** | Separates finite control, pure value computation, and effectful commit steps, optimizing each proved sub-region independently. | Introduces chunked reductions, specialized numeric parsers, and buffering strategies, verifying each precondition separately. | Expanding the replacement boundary requires matching numeric, loop, memory, and behavioral proofs. |

Crucially, both tiers can emit the exact same target machine instructions. The highest-leverage output of posterior search is rarely brute-forcing a slightly shorter shift sequence for one fixed expression tree—it is **discovering a better intermediate problem formulation**, such as narrowing *"compute all matching bit positions"* down to *"find only the first matching bit"*, or noticing that a family of byte classes shares two compact nibble lookup tables. Merely allocating more search time to a single expression tree cannot invent cross-iteration algorithmic transformations.

---

## From Source Code to Replaceable Regions

### Preserving Ordered Decision Semantics

Pattern matching evaluates the scrutinee once (according to its observation contract) and tests candidate patterns in strict source order:

- If an inner guard fails, matching continues to the next candidate.
- In an `or` pattern, once the first alternative matches, a failure in an outer arm guard advances to the **next arm** rather than backtracking unpredictably.
- Two candidates targeting the same arm body may bind the same identifier from different structural fields or bit slices.

Any decision-tree or automaton optimization must preserve **binding provenance**, **arm actions**, **resource cleanup obligations (`Once`/`Drop`)**, and **failure continuations**:

1. **Matrix splitting and residual sharing:** The compiler may split pure structural/value tests using a pattern matrix and share identical residual subtrees. Residual equality must account for all four components: known path facts, observed memory version, candidate bindings, and successor continuations.
2. **Effect and move barriers:** At any unknown guard, `case` view call, affine move, or `Drop` point, source order is strictly preserved; pure optimization may proceed independently on either side of the barrier. Ownership transfer and side-effect delivery commit **only after** the governing guard succeeds.
3. **Coverage approximations are not codegen specs:** Conservative static exhaustiveness/coverage approximations must never be used directly to drop runtime checks or generate runtime dispatch code. See [Maranget's decision-tree compilation study](https://moscova.inria.fr/~maranget/papers/ml05e-maranget.pdf) for the trade-offs between test-order heuristics and DAG subtree sharing.
4. **Representation (`pattern enum`) discipline:** For bit-encoded `enum` types, strictly separate three operations: (a) observing raw input bits, (b) accepting a valid encoding, and (c) extracting payload fields.
   - Variant groups represent sets of leaf encodings, and runtime dispatch must inspect the actual concrete encoding.
   - For incomplete encodings (where some raw bit patterns do not correspond to any valid variant), rejection edges on raw input must be retained.
   - Only when a value is already known to be a valid inhabitant of the `enum` may the optimizer exploit the impossibility of invalid bit patterns.
   - For cross-element patterns (`^attrs.layout.dst`), every multi-element read requires available-length evidence; matching a leading byte never proves that subsequent continuation bytes exist in the buffer.

### Separating Pure Value Computation from External Behavior

Every candidate synthesis region must declare five explicit components:

1. **Entry precondition `P`** (valid input domain, bounds, alignment, and active path facts);
2. **Input value snapshots** (fixed logical values captured at region entry);
3. **Required outputs**;
4. **Control exits**;
5. **Boundary behaviors** (side effects, traps, allocations, and resource obligations kept outside the pure core).

Within the pure bit-mapping core:

- Concatenation `++` places the left operand in the more-significant bits and the right operand in the less-significant bits; bit index `0` is always the least-significant bit.
- Hardware endianness applies **only** at memory read/write boundaries.
- Fixed extractions, concatenations, and zero-extensions normalize to an output-ordered list of source bit intervals.
- Multi-source boolean operations retain their circuit structure; dynamic slice offsets retain their range-proof obligations.
- Zero-width results (`BitVec<0>`) still preserve operand evaluation and endpoint validation obligations; multi-word mappings are never silently truncated to host machine-word integers.

#### Observational Equivalence Proof Obligation

For a pure value region with valid entry precondition `P` and actual caller observation projection `O`, the verifier checks for counterexamples to:

```text
P(x) => defined(candidate, x) and O(candidate(x)) = O(reference(x))
```

Strict rules on narrowing the observation projection `O`:

- **Check every consumer:** Narrowing `O` requires auditing **all** uses of the region's output. For example, if a bitmask is consumed both to locate the first set bit (`ctz`) and to count total matches (`popcount`), proving only that the lowest set bit agrees is unsound.
- **Fold `O` inside the region:** Whenever a narrowed observation is exploited, absorb `O` into the candidate region itself so that the external boundary once again satisfies full value equality.
- **No global merging of conditional equalities:** An equality that holds only under one branch guard or one narrowed observation projection `O` must never be merged into an unconditional global equivalence class.

#### External Purity and Resource Boundaries

Outside the pure core, the compiler must preserve input evaluation order, failure paths, control transfers, memory write-backs, and resource traces. Following [Runtime Purity](../resource-management/runtime-purity.md):

- `P3` relies on a valid scoped stability region;
- `P4` values remain pure yet may still diverge;
- `P5` guarantees termination only on inputs satisfying the declared entry domain;
- Effect rows never grant implicit I/O coalescing laws;
- In-place slice write-back captures a complete right-hand snapshot first and never aliases two distinct memory versions of the same location as one input.

Proving bit-level value equality never discharges any of these external behavioral obligations.

---

## Mechanically Deriving Block Scans

The compiler always retains a legal step-by-step scalar baseline first, then mechanically identifies provable vector/block-scan patterns within loops. The three regimes below are composable and may be applied to different segments within the same function.

### Regime 1: First Event

Suppose that over a byte interval `[p, end)`, encountering any ordinary byte has only one observable effect—advancing the cursor by `1`—while encountering a special byte triggers an action or exit.

For a fully readable block of `W` bytes indexed `0 .. W` in increasing address order, let bit `i` of mask `m` be `1` iff byte `i` requires stopping:

```text
m = classify(block)
k = W                    if m == 0
k = index_of_first(m)    otherwise
```

- When `m == 0`, advance `p` by `W` in one step.
- Otherwise, skip the `k` leading ordinary bytes and enter the original scalar branch at `p + k`. If only the position is carried out of the scan, the stable byte at `p + k` may be re-read to dispatch the exact action.
- **Two-part soundness proof:** (1) prove that `m == 0` implies all `W` bytes are ordinary and `m != 0` gives the exact smallest special index `k`; (2) establish the loop invariant that the processed prefix `[start, p)` matches the scalar baseline identically. Every special event executes inside the original branch in exact source order—never replayed.

**Mandatory memory-safety preconditions for full-block loads:** Before emitting a `W`-byte block load (both initially and after resuming past a first event), the compiler must prove:

1. `p <= end` and `end - p >= W`;
2. Valid provenance, initialization, alignment, and stability over all `W` bytes;
3. Extra speculative reads within `[p, p + W)` are completely unobservable (no `volatile`, no race).

Tail bytes with `end - p < W` default to the scalar loop; masked vector loads may be used **only** when the target ISA genuinely suppresses memory faults on masked-off lanes—reading past `end` and subsequently zeroing the excess bits is invalid. On `m == 0`, `index_of_first(m)` must never trigger undefined count-trailing-zeros behavior.

### Regime 2: Bounded Lookbehind

In loops such as UTF-8 validation, the legality of each byte depends on prefix automaton state. The compiler can **mechanically decide** whether, assuming no prior rejection has occurred, inspecting the most recent `k` bytes is always sufficient to uniquely recover the automaton's current live state:

1. **Construct and minimize the recognizer:** Build a deterministic recognizer for the exact required observation, remove unreachable states, and merge states with identical future behavior. For pure acceptance, partition iteratively by acceptance and per-symbol successors; if the loop also produces payloads, distinct error codes, or distinct actions, include those outputs in the equivalence partition.
2. **Compute state-pair separation sets (`D_0, D_1, ...`):** Let `D_0` be the set of all unordered pairs `{s, t}` of distinct reachable live states. To form `D_{j+1}` from `D_j`, step every pair `{s, t} in D_j` by every input symbol `c`: discard any resulting pair where the two states merge (`s' == t'`) or where either side enters a reject state, and deduplicate the remaining unordered pairs.
3. **Check convergence within budget:** The first index `k` with `D_k = empty` proves that every common suffix of length `k` leaves at most one surviving state. Reaching a non-empty fixed point (`D_{j+1} == D_j`) proves that arbitrarily long ambiguous suffixes exist (no finite lookbehind suffices). Because there are at most `n(n - 1) / 2` distinct pairs for `n` live states, the search stops cleanly at a fixed budget and never assumes a short window must exist.

When a bounded window `k` exists:

- Next-step validity reduces to a pure function of the `k` preceding bytes and the current byte, enabling SIMD/SWAR sliding-window validation that carries only the trailing `k` bytes (or an equivalent summary) across block boundaries.
- Block `0` starts from the automaton's initial state, and end-of-input separately checks final-state acceptance.
- For the earliest invalid position in any input, its entire prefix is valid—guaranteeing the earliest error is detected by the exact same rule, unaffected by invalid windows further ahead. When an error's reported start position precedes its detection byte (e.g., an incomplete multi-byte UTF-8 sequence), recovery computes the start of the failing unit.

**Scope boundary:** Bounded lookbehind excels at validation. When the caller also needs decoded scalar payloads, arbitrary long-distance offsets, or resource delivery, recovering recognizer state alone is insufficient—the compiler must preserve payload/position registers and ordered actions, or narrow the vectorized sub-region.

#### Worked State-Pair Trace (`D_0 -> D_1`)

Consider two contrasting minimal recognizers:

- **2-byte prefixed frames (`S0` = ready, `S1` = expecting continuation byte `0x80..=0xBF`):**
  - `D_0 = { {S0, S1} }`.
  - On any continuation byte `0x80..=0xBF`, `S0` rejects while `S1 -> S0` (pair discarded because one side rejects).
  - On any leading byte `0x00..=0x7F`, `S0 -> S0` while `S1` rejects (pair discarded).
  - Result: `D_1 = empty`! A lookbehind window of `k = 1` byte uniquely recovers the live state before every valid position.
- **Unescaped quote parity (`S_out` = outside string, `S_in` = inside string):**
  - `D_0 = { {S_out, S_in} }`.
  - On any ordinary ASCII letter `'a'`, `S_out -> S_out` and `S_in -> S_in`, yielding `{S_out, S_in}` again.
  - Result: `D_1 = D_0 = { {S_out, S_in} }` (non-empty fixed point). No finite lookbehind window suffices; the compiler cleanly transitions to Regime 3 (Cross-Block Transfer).

### Regime 3: Cross-Block Transfer

Some finite-state scans require arbitrarily distant history. For instance, in JSON scanning, an arbitrarily long run of plain ASCII letters preserves the distinction between *inside-string* and *outside-string*, so no fixed lookbehind window `k` can determine the meaning of the next `"` quote.

For any finite-control input block `B`, model `B` as a state-transition function `F_B: State -> State` mapping each possible entry state to its exit state:

- **Associative composition:** Adjacent blocks `A` and `B` satisfy `F_AB = F_B ∘ F_A`, with the empty block acting as the identity function.
- **Composing first-event tracking:** If the scan also records a first event per entry state, choose `A`'s event when `A` triggers one; otherwise feed `A`'s exit state into `B` and add `len(A)` to `B`'s event offset.
- **Sequential or parallel-prefix execution:** Cheap associative summaries—such as quote parity combined with trailing-backslash run parity—can advance block-by-block or via parallel prefix (scan) algorithms.
- **Verification and blowup limits:** Finite transfers are verified by comparing reachable state pairs, per-step outputs, and termination behavior against the reference—or by proving a `W`-step unrolling preserves the loop invariant and inducting over arbitrary input length. Unbounded nesting (JSON objects/arrays), observable stacks, allocation errors, and user callbacks remain in the original parser. Whenever the entry-state product grows too large to tabulate cheaply, keep scalar control or lift only inner fast-path scans.

#### Worked Composition of Adjacent Block Transfers

Suppose block `A` (length 16) flips quote parity (`F_A(out) = in`, `F_A(in) = out`) with no structural stop event, and block `B` (length 16) triggers a first structural event at local offset `5` when entered in state `in` (or at offset `11` when entered in state `out`):

```text
F_AB(out) = F_B(F_A(out)) = F_B(in)
first_event_AB(out) = 16 + first_event_B(F_A(out)) = 16 + 5 = 21
```

Because `F_A` and `F_B` are computed independently over disjoint 16-byte chunks and composed associatively, SIMD prefix-XOR (`pclmulqdq` / carryless multiply) or parallel prefix scans can resolve string parity across wide vectors without losing exact event positions.

---

## How Posterior Search Expands the Envelope

Posterior synthesis coordinates three explicit layers:

1. **Control layer:** Selects byte partitions, state summaries, loop segmentation, fast/slow path splits, and committed observation projections.
2. **Pure-value layer:** Searches bitmasks, integer arithmetic, bit permutations, and SIMD instructions subject to the control layer's domain and observation constraints.
3. **Target layer:** Validates hardware feature flags, instruction input domains (such as shift bounds and fault-safe loads), storage layouts, and calling conventions.

Multiple control plans should be allowed to request cost quotes from the pure-value layer independently—for example, comparing *"find the first matching byte directly"* against *"materialize a full bitmask consumed across multiple operations."*

### Equality Saturation, Extraction, and Cost Independence

- **Equality saturation (`egg`):** E-graphs share large families of equivalent expressions within bounded budgets (see [egg: Fast and Extensible Equality Saturation](https://arxiv.org/abs/2004.03082)). Even when a rewrite rule is formally proved, applying it still requires verifying bit widths, value domains, path conditions, target features, and active observations. A one-way conditional rewrite may be merged into an e-class **only** inside a local region where the equivalence is proved bidirectional; otherwise, evaluate it as a standalone candidate and verify the full region.
- **Multi-output extraction:** Extracting a concrete machine plan from an e-graph must weigh shared subexpressions across multiple outputs, critical-path dependency latency, constant materialization cost, register pressure, and code size. Exact algorithms exist for constrained graph structures (see [Optimal E-Graph Extraction](https://arxiv.org/abs/2408.17042)); production builds may run bounded extraction while retaining multiple top candidates.
- **Three strictly independent properties:** Being *proved semantically equivalent*, being *proved optimal under a cost model*, and *measuring faster on a specific physical CPU* are three separate facts—none implies the others.

### Unconditional Fallback Guarantee

Whenever replacement soundness cannot be formally established within budget, the compiler retains the previous verified plan or the original scalar baseline. An optimizer `Unknown` never relaxes language type/safety checks, and no legal Flurry program may ever depend on an external posterior rule package merely to compile.
