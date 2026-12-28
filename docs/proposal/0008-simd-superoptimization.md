# Proposal 0008 — Search Spaces, Verification, and Cost Models for SIMD Superoptimization

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/proposal/0008-simd-superoptimization.md)

2026-12-13 · Research Draft · Follow-up Experiments to [Proposal 0007's Dual-Driven Analysis](0007-bitvec-and-matching-automata.md)

**The compiler should first establish a sound proof lifting scalar loops into block operations, and only then hand short instruction sequences and constant synthesis to a searcher.** Under this division of labor, library authors write ordinary byte matches, state transitions, and numeric accumulations, while each synthesis component solves a sharply bounded, finite problem. Two standalone experiments illustrate the resulting trade-offs and boundaries:

- **JSON string stop-set classification:** Placing byte arithmetic and lookup tables inside the same search space discovers a single-table AVX2 path. In native microbenchmarks, this sequence reduces time when emitting full 32-byte masks, whereas on early-exit scans the ranking across candidates shifts with input length and hit position.
- **UTF-8 whole-string validation:** Given a fixed split between adjacent-byte classification and cross-byte continuation tracking, a synthesizer automatically derives all three lookup tables directly from the legal RFC 3629 encoding ranges and proves that error classification requires a strict minimum of 7 flag bits. Changing that architectural split requires recomputing the lower bound from scratch.

All findings in this document come from standalone experiments. Neither Luna's optimization pipeline, library source files, nor default build behavior has been modified yet, and end-to-end Flurry binaries have not been benchmarked.

### Architectural Separation of Concerns

```text
Readable Scalar Source (byte matches, DFA steps, digit loops)
        │
        ▼
[Structural Layer]  Prove relational loop-to-block lifting:
                    cursors, carried state, readable bounds, failure restart points
        │
        ▼
[Value Layer]       Solve finite multi-output subgraphs:
                    exact table elimination, set cover, CEGIS, e-graph extraction
        │
        ▼
[Target Layer]      Verify real ISA lowering (AVX2 / AArch64 NEON / SVE / RVV):
                    instruction semantics, scheduling model, call-site cost gate
        │
        ▼
Verified Fast Path  ──(timeout / unknown / negative delta)──►  Unconditional Baseline
```

---

## 1. Reusable Techniques from the Literature

SIMD superoptimization spans loop lifting, instruction-skeleton discovery, lane-layout planning, target-ISA retargeting, optimality bounds, rule generalization, and cross-algorithm exploration. The table below maps prior research systems onto the exact subproblems Flurry needs to solve:

| Engineering Problem | Prior Work and Scope of Applicability | Concrete Role in Flurry |
|---|---|---|
| Lifting arbitrary-length loops into finite search | [From Relational Verification to SIMD Loop Synthesis](https://www.microsoft.com/en-us/research/wp-content/uploads/2016/07/SimdSynth.pdf) derives loop restructurings and relational verification conditions first, then uses counterexample-guided inductive synthesis (CEGIS) to synthesize loop-free block bodies | First prove the relational contract across chunk boundaries—cursors, carried state, readable spans, and failure continuations. Strictly separate inductive loop proofs from intra-block bit manipulation |
| Discovering new instructions and immediates from existing IR | [Minotaur](https://arxiv.org/pdf/2306.00229) extracts depth-bounded LLVM SSA subgraphs using boundary values as inputs, enumerates instruction skeletons with symbolic constants, and formalizes 165 SIMD intrinsics; its [implementation](https://github.com/minotaur-toolkit/minotaur) supports offline search and caching | Treat byte-set tables, shift counts, and shuffle indices as unknown synthesis parameters. Preserve values still live outside the extracted subgraph so shared computation costs are never falsely discounted |
| Jointly reasoning about swizzles, packing, and data movement | [Diospyros](https://www.cs.cornell.edu/~asampson/media/papers/diospyros-asplos2021.pdf) applies equality saturation to small linear-algebra kernels; [Rake](https://ajroot.pl/publications/asplos2022-rake.pdf) on HVX synthesizes the arithmetic skeleton first and then solves for data-rearrangement shuffles | Use an e-graph to hold justified algebraic decompositions and solve lane layouts for each candidate; backtrack to alternative decompositions when data movement is too expensive or unsatisfiable. Floating-point reassociation always requires separate semantic justification |
| Scaling across multiple target instruction sets | [Hydride](https://hydride.cs.illinois.edu/files/2024/04/Hydride.pdf) extracts a shared semantic representation from ISA specifications, describing 3,557 instructions across x86, Hexagon, and Arm using 397 AutoLLVM operations | Define a compact semantic core with exact bit widths, lane grouping, saturation, and out-of-range index semantics, then let each backend provide verified target lowerings |
| Knowing when a solution is provably optimal | [HieraSynth](https://lsrcz.github.io/files/OOPSLA25.pdf) partitions search spaces hierarchically by instruction selection and prunes unsatisfiable subspaces; its RVV prototype reports ~700 selectable instructions and synthesized programs of 7–8 instructions | Declare optimality only relative to a fixed operator set and length/cost bound after every cheaper subspace is soundly proved unsatisfiable. Subspaces that time out must remain tagged `unknown`, never `unsat` |
| Turning a single hit into a reusable compiler rule | [Hydra](https://2024.splashcon.org/details/splash-2024-oopsla/27/Hydra-Generalizing-Peephole-Optimizations-with-Program-Synthesis) generalizes concrete LLVM peepholes across bit widths; [absolut](https://fuzzypixelz.com/articles/absolut/) synthesizes pairs of nibble lookup tables for byte classification, treating category codes themselves as unknowns | Store specific instances, precondition-guarded generators, and per-instance proofs separately. Category encodings may be treated as free synthesis variables only when consumers never observe their numeric representation |
| Proposing cross-algorithm candidates | [STOKE](https://stanfordpl.github.io/stoke/) uses stochastic search; [LLM-Vectorizer](https://www.microsoft.com/en-us/research/publication/llm-vectorizer-llm-based-verified-loop-vectorizer/) generates loop rewrites and filters them through bounded verification | Generate templates, lane layouts, or fast paths offline while keeping the proof obligation and independent verifier fixed. Candidate generators never decide which observable behaviors may be dropped |

### Verification Boundaries and Realistic Speedup Expectations

The [Tacit experiment](https://tacitresearch.com/blog/proved-faster-machine-code/) cited in [Proposal 0001](0001-posterior-superoptimization-and-rule-packages.md) highlights a foundational principle: **fix the exact observable behavior first, and only then allow the searcher complete freedom over implementations.** At the LLVM IR level, [Alive2](https://github.com/AliveToolkit/alive2) verifies whether a target snippet refines the source snippet, accounting for domain restrictions, `poison`, and preconditions. However, Alive2's bounded loop unrolling cannot by itself prove equivalence for arbitrary-length inputs, nor can it recover Flurry resource lifetimes, allocator contracts, or evaluation-order guarantees that have already been erased before LLVM IR.

Published whole-benchmark speedups also set realistic engineering expectations. [Minotaur's evaluation on Cascade Lake](https://2024.splashcon.org/details/splash-2024-oopsla/109/Minotaur-A-SIMD-Oriented-Synthesizing-Superoptimizer) reports an average speedup of 7.3% on GMP and 1.5% on SPEC CPU 2017. That profile argues strongly for hotspot-driven offline search rather than unbounded search during interactive compiles. For Flurry, every candidate must be evaluated separately across library throughput, short-input latency, code size, compilation time, and cache hit rate.

---

## 2. JSON Experiment: Synthesizing Lookup Instructions and Constants from a Predicate

In [json_kit_neo's `read_json_str`](../../packages/json_kit_neo/src/reader.fl), scanning a JSON string requires finding the first quotation mark (`"`), backslash (`\`), or ASCII control byte (`< 0x20`). The [legacy scanner](../../packages/json_kit/src/reader.fl) already relies on [std.simd.bytes.find_json_escape_mask_32](../../library/std/simd/bytes.fl).

In readable Flurry source, the scalar predicate over a single byte is trivial:

```flurry
-- Scalar source predicate lifted by the structural layer into a 32-byte block mask.
pub fn is_json_string_stop(b: u8) -> bool {
    b < 0x20u8 or b == 0x22u8 or b == 0x5Cu8
}
```

Fix the lifted block contract to 32 initialized, readable bytes. For each byte position `i ∈ [0, 31]`, output bit `i` of a 32-bit mask must equal the predicate (written in decimal):

```text
P(x) = (x < 32) ∨ (x = 34) ∨ (x = 92)        for x ∈ [0, 255]
```

Requiring the **full 32-bit mask** guarantees that every hit inside the chunk remains observable (as needed for multi-hit writers or structural passes). When a caller needs only the first event, it takes the lowest set bit (`tzcnt`) of a non-zero mask and inspects the original byte at that offset to distinguish quotes, backslashes, and control characters. String escaping on write likewise retains the raw byte payload to format control codes. Notice that this contract is strictly narrower than `classify_json_64`, which simultaneously produces separate masks for whitespace, structural characters, quotes, and backslashes.

### Eliminating the Unknown Table Before Enumerating Short Programs

Rather than naively searching over all `2¹²⁸` possible 16-byte lookup tables, the [search script](../../development/repros/simd_byte_search.py) solves the table algebraically for each fixed arithmetic skeleton. It exhaustively enumerates the identity map plus six lane-wise byte operations—unsigned maximum (`vpmaxub`), unsigned saturating subtraction (`vpsubusb`), bitwise AND, bitwise OR, bitwise XOR, and modulo-256 addition—each paired with all 256 immediate constants, yielding **1,537 skeleton instances**.

Each skeleton carries an unknown 16-byte table `T` broadcast identically across both 128-bit lanes of a 256-bit AVX2 register. Following [VPSHUFB semantics](https://www.felixcloutier.com/x86/pshufb), each byte lane evaluates:

```text
y   = f(x, c)
z   = if y >= 128 then 0 else T[y & 15]
hit = (y == z)
```

For a fixed skeleton `(f, c)`, feasibility of `T` is decided in `O(256)` time:

1. **Member constraints:** Every true input `x` (`P(x) == true`) requires `y < 128` (otherwise `z = 0`, which can never equal `y >= 128`), and uniquely forces the table slot `T[y & 15] = y`.
2. **Conflict detection:** If two true inputs produce distinct values `y₁ ≠ y₂` sharing the same low nibble `y₁ & 15 == y₂ & 15`, the skeleton is immediately proved infeasible.
3. **Safe filler assignment:** Every unconstrained table slot `i` is filled with `i XOR 1`. Because `(i XOR 1) & 15 != i`, no input `y` hashing to slot `i` can ever satisfy `y == T[y & 15]`.
4. **Full 256-input verification:** Evaluate the resulting table over all 256 byte values to reject any collision where a non-member maps to the same `y` as a member.

This yields a **complete decision procedure** over the entire template without enumerating `2¹²⁸` tables. Because every operation depends solely on the current byte lane and loop-invariant constants, single-byte equivalence lifts directly and soundly to all 32 lanes in parallel. Introducing cross-lane carries or permutations would invalidate lane-independence and require a separate multi-byte proof.

| Byte Predicate | Feasible Skeleton Instances | Synthesis Outcome |
|---|---:|---|
| JSON whitespace (`09, 0A, 0D, 20`) | 254 | Identity map (`y = x`) already succeeds |
| ASCII digits (`30–39`) | 348 | Identity map already succeeds; still compare cost against range-check arithmetic |
| ASCII hexadecimal digits (`30–39, 41–46, 61–66`) | 0 | No solution in this template; retain range-check or two-table candidates |
| Six JSON structural bytes (`[ ] { } : ,`) | 0 | No exact solution over all 256 raw bytes; adding preconditions or relaxing to a pre-filter requires separate verification |
| JSON string stop set (`00–1F, 22, 5C`) | 6 | Unsigned max and unsigned saturating subtraction each succeed with constants `29`, `30`, and `31` |

#### Worked Lane Trace for `vpmaxub(x, 31)` and `vpsubusb(x, 31)`

Instance counts reflect `(op, constant)` pairs (permitting semantically equivalent mappings and constructing one table per pair). For the string stop set, constant `31` minimizes occupied table slots for both instructions:
- **Unsigned max (`vpmaxub(x, 31)`):** Collapses all 32 control bytes `0..31` onto `31`, leaves `34` and `92` intact, and occupies only 3 slots (`15 -> 31`, `2 -> 34`, `12 -> 92`).
- **Unsigned saturating subtraction (`vpsubusb(x, 31)`):** Collapses `0..31` onto `0`, maps `34 -> 3` and `92 -> 61`, and occupies only 3 slots (`0 -> 0`, `3 -> 3`, `13 -> 61`).

The table below traces representative inputs across both synthesized plans (unconstrained slots hold `i XOR 1`):

| Input `x` (Dec / Char) | Expected `P(x)` | `max`: `y = max(x, 31)` | `max`: `slot`, `z = T[slot]` | `max`: `y == z` | `subs`: `y = sat_sub(x, 31)` | `subs`: `slot`, `z = T[slot]` | `subs`: `y == z` |
|---|---|---:|---|---:|---:|---|---:|
| `0` (NUL) | `true` | `31` | `15`, `31` | `true` | `0` | `0`, `0` | `true` |
| `31` (US) | `true` | `31` | `15`, `31` | `true` | `0` | `0`, `0` | `true` |
| `32` (`' '`) | `false` | `32` | `0`, `1` | `false` | `1` | `1`, `0` | `false` |
| `34` (`'"'`) | `true` | `34` | `2`, `34` | `true` | `3` | `3`, `3` | `true` |
| `65` (`'A'`) | `false` | `65` | `1`, `0` | `false` | `34` | `2`, `3` | `false` |
| `92` (`'\\'`) | `true` | `92` | `12`, `92` | `true` | `61` | `13`, `61` | `true` |
| `128` (high) | `false` | `128` | `>= 128` -> `z = 0` | `false` | `97` | `1`, `0` | `false` |
| `255` (high) | `false` | `255` | `>= 128` -> `z = 0` | `false` | `224` | `>= 128` -> `z = 0` | `false` |

All high-bit inputs (`128..255`) are verified exhaustively and guaranteed never to false-hit.

This solution uses **one** lookup table rather than two. The 3-bit lower bound proved in [Proposal 0007](0007-bitvec-and-matching-automata.md) strictly constrains the two-table `H[hi] & L[lo] != 0` template; introducing lane arithmetic and equality comparison strictly enlarges the expressive power. This also demonstrates an architectural lesson for e-graphs: an equality-saturation engine equipped only with boolean and comparison rewrites cannot discover this sequence unless an external generator actively proposes constant-parameterized table candidates.

### Generated Assembly and Microbenchmark Timings

The [native benchmark](../../development/repros/simd_byte_bench.c) reproduces the library's comparison-based predicate via C intrinsics inside the exact same loop harness as the two synthesized candidates. Compiling with Clang 23.1.5 (`-O3 -mavx2`) yields the following per-32-byte core instructions (counting data loads and scalar mask extraction, while omitting hoisted loop-invariant constants, shared loop control flow, and result stores):

| Strategy | Core Instructions per 32 Bytes | Instruction Count |
|---|---|---:|
| Comparison baseline | `vmovdqu` load, `vpminub`, `3 × vpcmpeqb`, `2 × vpor`, `vpmovmskb` | 8 |
| Synthesized `max` | `vpmaxub` (folded memory source), `vpshufb`, `vpcmpeqb`, `vpmovmskb` | 4 |
| Synthesized `subs` | `vmovdqu` load, `vpsubusb`, `vpshufb`, `vpcmpeqb`, `vpmovmskb` | 5 |

Because unsigned maximum is commutative, the compiler folds the memory load directly into `vpmaxub`, whereas non-commutative `vpsubusb` preserves operand order and keeps a separate load. Static instruction counts do not translate directly into µops or cycle latency: in the table variants, `vpshufb` has a serial dependency on the preceding arithmetic, whereas the baseline's multiple `vpcmpeqb` instructions can execute partially in parallel.

#### Measured Timings on Ryzen 9 9950X3D

Benchmarks ran on Linux x86-64 pinned to logical core 2 of an AMD Ryzen 9 9950X3D, reusing a 64 KiB resident buffer. Each run rotated across the three implementations in order, taking 15 samples of 1,024 full buffer traversals per implementation. Nine independent processes were launched; the table reports the **median of per-run medians** and `[min–max]` range across the 9 runs, in **ns / output** (one mask per 32 bytes for row 1; one zero-based hit offset per record for rows 2–5, returning record length on miss):

| Workload | Comparison Baseline | Synthesized `max` | Synthesized `subs` |
|---|---:|---:|---:|
| Full mask (per 32 B) | `0.307 [0.301–0.340]` | `0.244 [0.238–0.275]` | `0.251 [0.236–0.288]` |
| 32 B record, hit at index 4 | `0.472 [0.470–0.476]` | `0.444 [0.442–0.447]` | `0.450 [0.448–0.456]` |
| 128 B record, hit at index 127 | `1.531 [1.519–1.547]` | `1.516 [1.392–1.525]` | `1.163 [1.127–1.464]` |
| 1,024 B record, hit at index 1,023 | `12.153 [12.090–12.273]` | `12.048 [12.022–12.194]` | `8.285 [7.921–12.709]` |
| 1,024 B record, no hit | `12.144 [12.105–18.683]` | `12.365 [12.228–18.703]` | `7.929 [7.760–14.437]` |

On full-mask generation, `max` cuts runtime by approximately 21% compared to the comparison baseline. On long no-hit records, however, `max` overlaps the baseline's timing range, while `subs` shows noticeably lower medians alongside substantial run-to-run variance whose exact microarchitectural cause was not isolated in this measurement. Ranking candidates purely by instruction count would have discarded `subs` before measuring it. In the compiler, target scheduling models such as [llvm-mca](https://llvm.org/docs/CommandGuide/llvm-mca.html) should narrow the candidate set, followed by call-site evaluation that accounts for constant materialization, register pressure, branch misprediction, and tail handling.

**Measurement scope caveats:** The full-mask input uses deterministic bytes `(73 × i) mod 256`; early-exit tests place a single quote at a fixed offset among `'a'` bytes with completely predictable branches and record lengths divisible by 32. Before timing, every variant checks all 256 byte values individually across all 32 lanes and verifies exact output equality on every benchmark buffer. These measurements apply solely to this C microbenchmark—mixed real-world string lengths, unaligned accesses, tail blocks, allocation-bearing parsers, and other CPU microarchitectures remain unmeasured.

---

## 3. UTF-8 Experiment: Synthesizing Three Lookup Tables from the Scalar DFA

Section 6 of the [Keiser and Lemire lookup algorithm](https://arxiv.org/pdf/2010.03090) factors UTF-8 validation into adjacent-byte classification combined with lookbehind continuation demand. In this experiment, we fix the paper's structural decomposition and nibble-indexing scheme, **providing the synthesizer only the abstract error relation—with zero pre-populated table entries and zero pre-assigned error bits.** The [reproduction script](../../development/repros/simd_utf8_search.py) builds the ground-truth scalar DFA directly from [RFC 3629 §4](https://www.rfc-editor.org/rfc/rfc3629.html#section-4).

Let `p` be the previous byte and `x` the current byte, prepending a virtual ASCII byte before index 0. Local adjacent-pair classification splits into three cases based on `p`:

1. **When `p` is ASCII (`00–7F`):** Any continuation byte `x ∈ [80, BF]` is an immediate error.
2. **When `p` is a lead/high byte (`C0–FF`):** `p` must be a legal lead byte and `x` must lie in its allowed second-byte range. Errors on illegal leads (`C0`, `C1`, `F5–FF`) may be deferred until the `(p, x)` pair is checked.
3. **When `p` is a continuation byte (`80–BF`):** If `x` is also a continuation byte, assert a dedicated flag bit (`0x80`); whether two consecutive continuation bytes are valid depends on earlier bytes (`i - 2` and `i - 3`).

All remaining `(p, x)` combinations output zero. Notice that none of these local rules depend on the low nibble of `x`. The resulting template is:

```text
flags(i)       = A[p >> 4] & B[p & 15] & C[x >> 4]
expect_pair(i) = (byte[i−2] >= 0xE0) ∨ (byte[i−3] >= 0xF0)
bad(i)         = flags(i) ≠ (if expect_pair(i) then 0x80 else 0)
```

Because `bad(i)` checks inequality against `0x80` (when a second/third continuation is expected) or `0` (otherwise), an already-illegal lead byte is permitted to set additional low error bits without affecting overall validity. Across chunk boundaries, the trailing bytes of the previous chunk must flow into the next chunk—history must never be reset at 128-bit lane boundaries or vector boundaries. At EOF, feeding one logical virtual ASCII byte flushes both pending continuation demands and any deferred illegal-lead errors without reading memory beyond the buffer end.

### Why 7 Error Bits Are Both Necessary and Sufficient

In the 3-table product `A[p >> 4] & B[p & 15] & C[x >> 4]`, each error bit position represents a 3D Cartesian product (a combinatorial box `U × V × W`) inside the `16 × 16 × 16` boolean error tensor indexed by `(p >> 4, p & 15, x >> 4)`.

The synthesizer finds a minimum exact cover via three steps:
1. Merge identical slices of the `16 × 16 × 16` error tensor to compress symmetries.
2. Enumerate candidate subsets for dimensions 1 and 3 (`U` and `W`), compute the maximal compatible index set `V` in dimension 2 such that `U × V × W` contains **only** error cells, and discard any box strictly contained in another.
3. Solve the minimum set-cover problem over all error cells using the maximal boxes.

The exact optimum yields **7 error bits**, leaving bit 7 (`0x80`) free to encode consecutive continuation bytes—fitting all 8 flags inside a single byte per lane.

#### Independent 7-Pair Fooling-Set Lower Bound

An independent proof confirms that 6 error bits are strictly impossible. Consider the following seven byte pairs (hexadecimal):

```text
02 80    C2 00    C1 80    ED A0    E0 90    F0 80    F4 A0
```

| Witness Pair | Coordinates `(p >> 4, p & 15, x >> 4)` | Why the Pair Is Illegal | Example Legal Cross-Pair When Merged |
|---|---|---|---|
| `02 80` | `(0, 2, 8)` | Unexpected continuation byte after ASCII | Merging with `C2 00` covers `(C, 2, 8)` = `C2 80` (valid 2-byte sequence) |
| `C2 00` | `(C, 2, 0)` | Missing continuation after valid 2-byte lead | Merging with `02 80` covers `(0, 2, 0)` = `02 00` (valid ASCII pair) |
| `C1 80` | `(C, 1, 8)` | Overlong 2-byte lead `C1` | Merging with `C2 00` covers `(C, 2, 8)` = `C2 80` (valid 2-byte sequence) |
| `ED A0` | `(E, D, A)` | UTF-16 surrogate range (`U+D800..U+DFFF`) | Merging with `E0 90` covers `(E, 0, A)` = `E0 A0` (valid 3-byte prefix) |
| `E0 90` | `(E, 0, 9)` | Overlong 3-byte sequence (`< U+0800`) | Merging with `F0 80` covers `(F, 0, 9)` = `F0 90` (valid 4-byte prefix) |
| `F0 80` | `(F, 0, 8)` | Overlong 4-byte sequence (`< U+10000`) | Merging with `F4 A0` covers `(F, 4, 8)` = `F4 80` (valid 4-byte prefix) |
| `F4 A0` | `(F, 4, A)` | Exceeds Unicode maximum (`> U+10FFFF`) | Merging with `ED A0` covers `(E, 4, A)` = `E4 A0` (valid 3-byte prefix) |

Every one of these 7 pairs is illegal. Yet for any two distinct pairs chosen from the 7, mixing their three coordinates `(p >> 4, p & 15, x >> 4)` produces at least one **legal** (non-error) byte pair. For example, if `E0 90` (`(E, 0, 9)`) and `F0 80` (`(F, 0, 8)`) shared a single error bit, that bit's Cartesian box would necessarily cover `(F, 0, 9)` = `F0 90`, falsely rejecting a valid 4-byte UTF-8 lead prefix. The reproduction script verifies all `C(7, 2) = 21` pairs exhaustively. Therefore, within this `A & B & C` low-bit-nonzero error template, all 7 error bits are strictly irreducible. Adopting mutually exclusive category encodings, different nibble indexing, or auxiliary arithmetic changes the template and requires proving a fresh lower bound.

### Lifting Adjacent-Byte Verification to Arbitrary-Length Strings

Checking individual byte pairs alone does not prove whole-string equivalence. The script performs a two-stage proof:

1. **Exhaustive pair check:** Verify the synthesized 3-table output on all `256 × 256 = 65,536` byte pairs.
2. **Product-automaton reachability check:** Traverse the synchronous product of the RFC 3629 scalar DFA and the table-driven recognizer starting from their joint initial state. The table-driven recognizer tracks only:
   - The previous byte `p`,
   - Whether `byte[i - 2] >= 0xF0`,
   - Whether a consecutive continuation pair is currently expected, and
   - An absorbing error flag.

At every reachable product state, the script checks that both automata produce the exact same EOF acceptance decision (after feeding the virtual trailing ASCII byte), then explores all 256 byte transitions. The reachable product graph contains exactly **385 states and 98,560 transitions**, with 100% EOF agreement across every reachable state. Because every finite byte string of any length lands in one of these 385 reachable states, the synthesized table recognizer is proved equivalent to the RFC 3629 DFA over **all** finite inputs of arbitrary length.

#### Worked Trace on Valid, Overlong, and Deferred-Lead Inputs

The table below illustrates how `flags(i)`, `expect_pair(i)`, and `bad(i)` interact across three representative sequences (with virtual ASCII `0x00` before index 0 and at EOF):

| Sequence | Step `(p -> x)` | `flags(i)` Role | `expect_pair(i)` | `bad(i)` | Notes |
|---|---|---|---|---|---|
| `F0 90 80 80` | `00 -> F0` | `0` (valid lead) | `false` | `false` | Starts 4-byte sequence |
| (valid) | `F0 -> 90` | `0` (`90` allowed after `F0`) | `false` | `false` | Valid second byte |
| | `90 -> 80` | `0x80` (two continuations) | `true` (`byte[i-2] = F0 >= E0`) | `false` | Matches expected `0x80` |
| | `80 -> 80` | `0x80` (two continuations) | `true` (`byte[i-3] = F0 >= F0`) | `false` | Matches expected `0x80` |
| | `80 -> EOF` | `0` (ASCII after cont) | `false` | `false` | Clean EOF accept |
| `E0 90 80` | `00 -> E0` | `0` | `false` | `false` | Starts 3-byte sequence |
| (overlong) | `E0 -> 90` | Nonzero low error bit | `false` | `true` | Rejected immediately at index 1 |
| `C0 41` | `00 -> C0` | `0` (deferred illegal lead) | `false` | `false` | Error deferred by one byte |
| (illegal lead) | `C0 -> 41` | Nonzero low error bit | `false` | `true` | Caught at index 1; scalar fallback reports index 0 |

#### Remaining Verification Obligations Before Deployment

This finite-state proof covers only the abstract table-driven recognizer. It does **not** yet verify:
- SIMD cross-lane shifts (`vpalignr` / lane-crossing shuffles), tail masking, or wide-load memory safety in lowered instructions;
- Direct forwarding of the first error bit position to [std.text.utf8.validate_utf8_raw](../../library/std/text/utf8.fl). For instance, on input `C0 41`, the deferred-lead table flags an error at byte index 1 (`0x41`), whereas the scalar decoder fails immediately at byte index 0 (`0xC0`).

To preserve exact diagnostics, any error detected in a chunk must restart scalar decoding from the most recent proven valid code-point boundary—including the start of any incomplete sequence carried over from the preceding chunk—so each public entry point preserves its exact error index, offending byte length, and error kind.

---

## 4. Concrete Recommendations for Existing Proposals

Aligning with the [three projection layers of Proposal 0003](0003-pipeline-projection-ir-and-plugin-architecture.md), verification and synthesis responsibilities should be staged and accepted separately:

1. **Structural layer — prove block operations first.** Extract acceptance predicates, payloads, and continuations from checked raw byte matches while preserving guard evaluation order and failure edges, resolving the [partial-enum `transmute` unsoundness identified in Proposal 0007](0007-bitvec-and-matching-automata.md). Lift loops into full-mask, first-event, finite-state-transfer, or bounded-reduction plans with explicit no-hit values, inter-chunk carried states, and scalar fallback restart points. Prove readable bounds, initialization, aliasing, and observation ordering separately—a pure function call never by itself authorizes widening memory reads.
2. **Value layer — solve multi-output subgraphs.** Because [bitvec_opt's `Region`](../../compiler/bitvec_opt/src/ir.rs) currently allows only one output root, extend it to jointly represent acceptance bits, extracted payloads, carried chunk state, and values live outside the region. Use mechanically generated comparisons, bitsets, shifts, and reductions as a guaranteed valid baseline. Solve small table templates via direct enumeration or exact cover, and deploy CEGIS on larger search spaces:
   - Synthesize a candidate program satisfying a finite set of sample inputs;
   - Query a SAT/SMT solver for any input satisfying all preconditions that causes source and candidate outputs to diverge;
   - If `sat`, add the counterexample to the sample set and iterate;
   - Accept the candidate only on `unsat` (zero counterexamples exist).

   Skeletons, constants, and lane permutations can all serve as synthesis unknowns. Store verified equivalences in an e-graph and extract using shared-DAG cost accounting so shared subexpressions are never double-counted or falsely eliminated.
3. **Target layer — verify real ISA lowering.** Target backends must respect exact instruction semantics rather than transferring x86 assumptions blindly:

| Target ISA | Relevant Table / Arithmetic Semantics | Lowering Implication |
|---|---|---|
| **x86-64 AVX2** | [x86 bindings](../../library/std/asm/x86.fl) already expose `vpmaxub`, `vpshufb`, `vpcmpeqb`, and `vpmovmskb`. `vpsubusb` saturates unsigned bytes, unlike the wrapping `vpsubb` currently bound | Bind unsigned saturating subtraction explicitly before emitting `subs` candidates |
| **AArch64 NEON** | [Single-table `TBL`](https://arm.jonpalmisc.com/latest_aarch64/tbl_advsimd) zeroes any lane whose index is `>= 16`, so `TBL(T, y)` fails even for `y = 34` (`"`) | Evaluate `TBL(T, y & 15) == y`: because every valid stop-set table entry is `< 128`, high-bit bytes (`>= 128`) still cannot false-match; re-select mask reduction and benchmark on target |
| **Scalable Vectors (SVE / RVV)** | Runtime-variable vector length with active-lane predicates | Prove active-lane predication, tail masking, and cross-lane carry semantics directly; fixed-width 256-bit proofs do not generalize automatically |

### Minimal Deliverable for a Posterior Rule Package

The smallest useful posterior rule package is a **table-lookup generator parameterized by a 256-bit membership bitmap**, packaged with explicit preconditions, required target features, replayable verification output, and a baseline fallback. Under [Proposal 0002's layered execution architecture](0002-meta-runtime-invoke-and-layered-execution.md):
- Fixed rewrites and pre-solved constants live in Tier 0 declarative data.
- Complex searches run offline or inside bounded Tier 1 execution.
- Acceptance verification always remains inside the compiler itself.

Keep proof caches and performance caches cleanly separated:

| Cache Layer | Partitioning Key | Behavior on Miss / Unknown / Timeout |
|---|---|---|
| **Verification Cache** | Source and candidate semantics, observable outputs, preconditions, bit widths, lane grouping, verifier version | Re-verify; `unknown` or timeout rejects candidate and falls back to baseline |
| **Performance Ranking Cache** | Verification cache key + CPU model, compiler flags, backend version, workload profile | Re-rank via target scheduler / micro-profile; negative cost delta retains baseline |

Consistent with the [division between mechanical optimization and posterior search](../program-synthesis/matching-automata.md), once a template is well understood—such as enumerating the 1,537 single-table instances with 256-byte verification, or running the 3-table UTF-8 cover within a fixed budget—it graduates into the deterministic mechanical tier, cached by membership bitmap. Posterior search should then focus on unexplored decompositions: jointly synthesizing multiple classification masks, altering the split between adjacent-byte checks and cross-chunk state, or fusing numeric validation and radix reduction into one shared subgraph. Every new decomposition must be verified from scratch and never inherit lower bounds from an older template.

### Verification Sequence for Evaluating Real Replacements

1. **JSON first-event and full-mask scanning.** Apply the single byte-set generator uniformly to whitespace, digits, string stop bytes, and unrelated user-defined byte sets. Exercise high-bit bytes, adjacent hits, empty slices, every alignment modulo vector width, and every tail remainder length. Verify slice borrow identity, failure cursor positions, and written prefixes on error. Any further move toward [simdjson-style structural indexing](https://arxiv.org/pdf/1902.08318) requires building separate verified cross-chunk transfers for escape parity, quotes, and token boundaries.
2. **UTF-8 whole-string validation.** Pit the 3-table lookup algorithm directly against Proposal 0007's direct finite-window formulation across pure ASCII, mixed multilingual text, every illegal sequence straddling lane and chunk boundaries, and truncated tails. Verify boolean results, error diagnostics, and exact memory read spans. JSON entry points that validate full input upfront must preserve UTF-8 error precedence.
3. **Decimal chunked reduction.** Pit [fast_num's 8-digit SWAR fold](../../packages/fast_num/src/lib.fl) against [SIMD pairwise multiply-add](https://lemire.me/blog/2018/10/03/quickly-parsing-eight-digits/). Starting from 8 ASCII digits already reduced by `0x30`, the three-stage pairwise reduction proceeds as:

```text
Stage 0 (8 × u8, each in [0, 9]):           d0   d1   d2   d3   d4   d5   d6   d7
Stage 1 (weights 10, 1 -> 4 × u16 ≤ 99):     [10·d0+d1] [10·d2+d3] [10·d4+d5] [10·d6+d7]
Stage 2 (weights 100, 1 -> 2 × u16 ≤ 9,999): [100·p0+p1]           [100·p2+p3]
Stage 3 (weights 10000, 1 -> u32 ≤ 99,999,999):         10000·q0 + q1
```

In readable Flurry source, the library specifies only the checked 8-digit decimal accumulation:

```flurry
-- Readable 8-digit decimal specification from which SWAR or SIMD folds are synthesized.
pub fn parse_8_digits(bytes: Array<u8, 8>) -> ?u32 {
    var acc: u32 = 0u32;
    var i: usize = 0usize;
    while i < 8usize {
        let d: u8 = bytes[i] -% 0x30u8;
        if d > 9u8 {
            return null;
        }
        acc = acc * 10u32 + d.as(u32);
        i = i + 1usize;
    }
    acc
}
```

The intermediate upper bounds (`99`, `9,999`, `99,999,999`) prove that intermediate saturation or narrowing is lossless. Cost accounting must include digit validation, loading, lane rearrangement, and 8-byte-only reads. Floating-point rounding accuracy, hard-case fallbacks, and lexical error precedence remain governed by independent contracts.

The first true acceptance milestone must measure four variants under identical inputs, error contracts, and target features: readable scalar source, default mechanical optimization, posterior candidates, and legacy hand-written kernels. Record the exact IR and assembly confirming substitution, separate cold-compile and warm-cache timings, and validate selections on held-out datasets excluded from search. Hand-written fast paths should be retired only when whole-package gains clearly justify maintenance removal.

| Acceptance Gate | Required Evidence Before Retiring a Hand-Written Kernel |
|---|---|
| **Functional equivalence** | Exhaustive verification on finite byte domains + product-automaton or relational proof for loops + exact diagnostic parity on failure paths |
| **Observed codegen activation** | Captured LLVM IR and target assembly confirming the synthesized sequence actually lowered without unintended spills |
| **Generalization check** | Measured throughput and short-input latency on held-out corpora not used during offline search |
| **Compile-time & cache cost** | Cold-compile overhead and warm verification/ranking cache hit rates reported separately |
| **Whole-package net gain** | End-to-end package throughput and code-size improvement justifying deletion of the manual fast path |

---

## 5. Reproduction Commands

Both synthesis and product-automaton verification scripts require only Python 3.9+ standard library modules when run from the repository root. The native microbenchmark additionally requires Linux x86-64 with AVX2 and Clang; adjust the `taskset` core number to match the host machine.

```sh
python3 -B development/repros/simd_byte_search.py
python3 -B development/repros/simd_utf8_search.py
for i in $(seq 1 9); do
    taskset -c 2 python3 -B development/repros/simd_byte_search.py --bench
done
```

To inspect the generated x86-64 AVX2 assembly directly, extract the generated table macros and constants from a single `--bench` run into a temporary header and compile `simd_byte_bench.c` to Intel-syntax assembly, checking both the full-mask and early-exit loops for `compare`, `max`, and `subs`:

```sh
dir=$(mktemp -d)
python3 -B development/repros/simd_byte_search.py --bench > "$dir/results"
grep -E '^(#define|static const)' "$dir/results" > "$dir/tables.h"
clang -std=c11 -O3 -mavx2 -I "$dir" -S -masm=intel \
    development/repros/simd_byte_bench.c -o "$dir/bench.s"
```
