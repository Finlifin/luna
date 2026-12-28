# Proposal 0001: Posterior Superoptimization and Rule Packages

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/proposal/0001-posterior-superoptimization-and-rule-packages.md)

- **Status**: Draft / Architecture Proposal
- **Date**: 2026-12-11
- **Core Driving Benchmarks**: `library/std/text/utf8.fl`, `packages/json_kit_neo`
- **Related Proposals**:
  - [Proposal 0007 — BitVec and Matching Automata: Optimization Ceiling and Dual-Driver Verification](0007-bitvec-and-matching-automata.md)
  - [Proposal 0002: Layered Trust Model and WASM Sandbox Execution for `meta.runtime.invoke`](0002-meta-runtime-invoke-and-layered-execution.md)
  - [Proposal 0003: `pipeline-projection` Layered IR and Rule/Backend Plugin Architecture](0003-pipeline-projection-ir-and-plugin-architecture.md)
- **Related Specifications**:
  - [BitVec Algebra](../program-synthesis/bitvec-algebra.md)
  - [Matching Automata](../program-synthesis/matching-automata.md)
  - [Pipeline Projection Overview](../pipeline-projection/index.md)
  - [Runtime Purity](../resource-management/runtime-purity.md)
- **Direct Inspiration**: Tacit Research — *Optimizing beyond the compiler with kernel-checked equivalence proofs* (`https://tacitresearch.com/blog/proved-faster-machine-code/`), which applies AI-guided rewriting to hot Arm64 machine code paired with Lean kernel-checked equivalence proofs (including cryptographic constant-time constraints), achieving an average 1.33× speedup on `unzip`, `ICU`, and `libsignal`. Flurry shifts this paradigm upstream onto a multi-layer IR that preserves purity, effects, `BitVec`, and `pattern enum` semantics alongside reusable rule packages, avoiding the fragility of one-off binary-level patches.

---

## 1. Core Vision: Posterior Superoptimization

General-purpose compiler optimization pipelines rely on fixed, architecture-agnostic heuristics. While those passes handle routine scalar cleanups well, they rarely synthesize domain-specific microarchitectural idioms—such as SIMD byte-class scanners, branchless SWAR bit-packing, or minimal field-key automata—from high-level, declarative, platform-independent library code (such as a UTF-8 codec or JSON parser written with `pattern enum` and `BitVec`). Conversely, hand-writing architecture-specific SIMD and SWAR routines directly inside library source code causes severe source bloat, duplicates business logic across ISAs, and degrades maintainability and portability.

This proposal introduces the **Posterior Superoptimization** paradigm, structured around four architectural principles:

1. **Complete decoupling of source code and target optimization**: Library authors write business logic exclusively in high-level, idiomatic, platform-independent Flurry using `pattern enum`, `BitVec` algebra, P0–P5 purity annotations, and algebraic effects. No target-specific intrinsics or inline assembly leak into canonical library implementations.
2. **Posterior discovery of domain equivalence rewrites**: For high-value libraries (such as `std.text.utf8` and `json_kit_neo`) and their real hot profiles on concrete microarchitectures, experts or AI-assisted search tools discover and distill algebraic and scheduling equivalences *after* the library is written, encoding them as E-Graph rewrite rules rather than fragile source edits.
3. **Packaging rules as independent Rule Packages**: Equivalence rewrite rules and target cost models are packaged as standalone Flurry optimization packages (for example, `utf8_opt_x86`, `json_opt_avx2`, `json_opt_neon`). Downstream binaries and workspace builds select and attach these rule packages through `pipeline-projection` without modifying the upstream library source.
4. **Zero-trust formal verification (AI proposal + SMT proof)**: When a rule package is published or loaded, the compiler invokes an SMT/SAT solver to verify the semantic equivalence of every rewrite rule before admitting it into the E-Graph. Only formally verified (sound) rules are accepted: search engines and AI provide creative candidate discovery, while SMT verification provides a 100% soundness guarantee.

### End-to-End Lifecycle

```text
  Canonical Flurry Library (std.text.utf8 / json_kit_neo)
      │  Preserves: P0-P5 purity, effect rows, BitVec<N>, pattern enum, &view, requires
      ▼
  Layer 1: Purity- & Effect-Aware Control-Flow / Automata IR (RVSDG + DecisionDag)
      │  Branch scheduling, I/O scheduling, pattern-automata lifting
      ▼
  Layer 2: Pure Value-Flow BitVec & SIMD E-Graph IR  ◄─── Rule Package (lhs <=> rhs)
      │  SMT-verified equality saturation + microarchitectural cost extraction
      ▼
  Layer 3: Target Machine / LLVM Lowering (SSE2/AVX2/AVX-512/BMI2, NEON/SVE, RVV)
```

---

## 2. Semantic Preconditions for Posterior Superoptimization

Scaling domain-specific rule packages and equality saturation in a production systems compiler depends less on the raw search algorithm than on the semantic cleanliness of the language and intermediate representations. Three structural obstacles commonly arise in conventional low-level compilation pipelines:

1. **Undefined-behavior and poison contamination at low IR levels**: When equality saturation or superoptimization (such as Souper) runs directly on low-level IR carrying `poison`, `undef`, `nsw`/`nuw` overflow undefined behavior, or implicit panic-ordering obligations, many algebraically natural bit-manipulation or branch-reordering identities fail formal refinement checks (such as Alive2) because edge-case overflow flags or trap orders diverge. Aggressive rules become unsound, whereas conservative rules fail to match real hot loops.
2. **Frontend semantic erasure**: High-level domain invariants—such as UTF-8 variable-length encoding structure, JSON byte classes, or protocol bit-field layouts—are lowered early into scattered memory loads, integer comparisons (`icmp`), and 256-byte lookup tables (LUTs). Once erased, mid-level optimizers cannot reliably reconstruct that a dispatch covers a complete 256-state partition or that bit concatenations are non-overlapping.
3. **Absence of first-class purity and effect boundaries**: Without explicit purity tiers and effect rows in the IR, an optimizer must rely on conservative alias and side-effect analyses to guess whether reordering branches, widening scalar byte loops into 16-byte or 32-byte SIMD vector pre-reads, or batching/coalescing I/O writes preserves observable behavior.

Flurry elevates these preconditions from fragile static analyses into **first-class language types and contracts** that survive intact into the optimization layers:

| Flurry Language Feature | Decisive Value for Equality Saturation and Scheduling Superoptimization |
|---|---|
| **P0–P5 Purity Tiers** | Precisely delineates computations that are side-effect-free, trap-free, and terminating. Pure expressions can be freely reordered, merged into E-Graph equivalence classes, speculated across branches, and hoisted as common subexpressions with mathematical certainty. |
| **Algebraic Effect Rows** | Explicitly isolates I/O and control-flow effects from pure value computation, giving **I/O batching and scheduling** as well as pure-code motion a statically provable soundness boundary. |
| **`BitVec<N>` Algebra** | Provides a finite-width, deterministic, pure bit-vector algebra with no `undef`, no `poison`, no undefined overflow, and no endianness ambiguity—allowing SMT solvers (using the `QF_BV` bit-vector theory) to discharge rewrite equivalence proofs in milliseconds to seconds. |
| **Exhaustive `pattern enum`** | Encodes valid bit/byte domains, mutual exclusion, and exhaustiveness directly in the type system for lexical classification, protocol headers, and UTF-8 encodings, eliminating the need to reverse-engineer semantics from scattered bitmasks and 256B LUTs. |
| **Memory Views and Preconditions** | `&view` reachability contracts and `requires` clauses supply direct formal bounds evidence for eliminating redundant bounds checks and justifying block-granularity SIMD vector loads. |

### Why Clean `BitVec<N>` Semantics Enable Instant SMT Discharge

Consider a rewrite that replaces a branchy or lookup-based ASCII whitespace check with a single 64-bit bitmask test when `b <= 0x20u8`:

```flurry
-- Canonical declarative classification in library code (zero target intrinsics)
fn is_json_ws(b: BitVec<8>) -> bool {
    b == 0x20 or b == 0x09 or b == 0x0A or b == 0x0D
}

-- Posterior rule target (pure total BitVec algebra, verified by QF_BV SMT):
-- For all b: BitVec<8>,
--   (b == 0x20 or b == 0x09 or b == 0x0A or b == 0x0D)
--   <=> (b <= 0x20) and (((0x100002600.as(BitVec<64>) >> b.as(BitVec<64>)) and 1) != 0)
```

Because every operator in `BitVec<N>` is total and free of `poison`/`undef`, the SMT solver translates both sides directly into bit-vector formulas over an 8-bit universal variable `b` and proves equivalence across all 256 possible inputs without side conditions or UB caveats.

Similarly, consider UTF-8 2-byte code-point assembly expressed declaratively through bit-field slicing and concatenation (`++`):

```flurry
-- Canonical library code: exact bit-field semantics, zero target-specific shifts or masks
fn decode_utf8_2byte(b0: BitVec<8>, b1: BitVec<8>) -> BitVec<11> {
    b0[0..5] ++ b1[0..6]
}

-- Layer 2 equality-saturation candidates (all SMT-equivalent over total BitVec<8>):
--   1. Portable shift-or:  (b0[0..5].as(BitVec<11>) << 6) or b1[0..6].as(BitVec<11>)
--   2. x86-64 BMI2 pext:   pext(b0 ++ b1, 0b0001_1111_0011_1111.as(BitVec<16>))[0..11]
```

Because `BitVec<8>` slicing and `++` carry exact widths and deterministic semantics, Layer 2 can place both the portable shift-or sequence and the BMI2 `pext` intrinsic into the same equivalence class and let the target microarchitectural cost model select whichever minimizes latency and uop pressure on the chosen CPU.

---

## 3. Layered Superoptimization IR and Pipeline Projection

To host distinct classes of domain rewrites—structural control-flow scheduling, pure bit-vector/SIMD algebraic saturation, and final instruction selection—Flurry inserts a three-layer superoptimization IR stack between frontend elaboration/IIR and final LLVM/machine lowering, exposed through `pipeline-projection` (see [Proposal 0003](0003-pipeline-projection-ir-and-plugin-architecture.md)).

### Layer 1: Purity- and Effect-Aware Control-Flow / Automata IR (RVSDG + DecisionDag)

Layer 1 preserves `pattern enum` definitions, structured loops and regions, P0–P5 purity tiers, and algebraic effect rows. It performs structural and scheduling transformations that require control-flow and effect awareness:

- **Branch Scheduling**: Uses P0–P5 purity facts to safely reorder guard evaluations, merge redundant predicates, and outline cold error, escape-sequence, and cleanup paths behind `^cold` boundaries so the hot path stays compact inside the L1 instruction cache.
- **I/O Scheduling**: Uses algebraic effect-row boundaries to coalesce small read/write buffer operations, eliminate redundant zero-initializations of transient parser state, and avoid store-forwarding stalls.
- **Pattern-Automata Superoptimization**:
  - Compiles struct-field key dispatch into minimal deterministic decision automata (length discrimination combined with 8-byte SWAR comparison trees).
  - Lifts byte-level `pattern enum` scanning loops (such as `JsonStringByte`) directly into 16B, 32B, or 64B SIMD block scans (`vpcmpeqb`/`vpcmpgtb` + `vpmovmskb` + `tzcnt`), eliminating 256-byte lookup table memory accesses.

### Layer 2: Pure Value-Flow Bit-Vector and SIMD E-Graph IR

Layer 2 extracts pure, alias-free value-flow subgraphs from Layer 1 and runs rule-package-driven **Equality Saturation**:

- Applies domain rewrite rules (`lhs <=> rhs`) supplied by verified rule packages, growing the E-Graph until saturation or a deterministic resource budget is reached.
- Extracts the globally optimal expression tree/DAG using a target CPU microarchitectural cost model that accounts for **instruction latency**, **micro-op count (uops)**, and **register pressure** (explicitly penalizing transformations that would trigger stack spills).
- Supports optional auxiliary proof obligations such as cryptographic constant-time preservation (forbidding secret-dependent branches or table lookups during rewriting).

### Layer 3: Target Machine / LLVM Lowering

Layer 3 lowers the extracted optimal plan directly into target architecture intrinsics and machine instructions:

- **x86-64**: SSE2, AVX2, AVX-512, BMI2 (`pdep`, `pext`, `tzcnt`, `pmaddubsw`, `pmaddwd`, `vpshufb`, `vpmovmskb`).
- **ARM64**: NEON, SVE.
- **RISC-V**: RVV.

Lowering directly from the extracted Layer 2 plan ensures that high-level domain equivalences are preserved intact rather than decomposed into scalar IR that downstream general-purpose passes might fail to re-recognize.

### Cross-Layer Walkthrough: Lifting a Declarative Byte Scanner

To illustrate how all three layers cooperate without leaking target specifics into source code, trace a JSON string-scanning loop written over an exhaustive `pattern enum`:

1. **Canonical Source**: The library defines `JsonStringByte` partitioning all 256 byte values into ordinary UTF-8 payload bytes, double-quote terminators (`0x22`), escape prefixes (`0x5C`), and illegal unescaped control bytes (`0x00..=0x1F`). The hot loop inspects bytes sequentially until a non-ordinary variant appears.
2. **Layer 1 Transformation**: Recognizing that the loop body is P4–P5 pure (or P3–P5 stable read-only/pure) over a bounded slice `&view`, that the `pattern enum` partition is exhaustive, and that escape/error arms are cold, Layer 1 outlines the escape and error handlers behind `^cold` boundaries and lifts the scalar scan into a vector predicate testing 16 or 32 bytes per iteration against `(b < 0x20) or (b == 0x22) or (b == 0x5C)`.
3. **Layer 2 Saturation**: The lifted pure vector predicate enters the E-Graph. Verified x86-64 AVX2 rules equate the unsigned `< 0x20` range test plus two equality checks with a signed/unsigned `vpcmpgtb`/`vpcmpeqb` combination (or `vpmaxub` trick), `vpor`, `vpmovmskb`, and `tzcnt`, scoring candidate DAGs against latency, uop ports, and live YMM/GPR pressure.
4. **Layer 3 Lowering**: The extracted minimum-cost DAG emits directly into AVX2 intrinsics with a compact hot loop and a cold tail/escape path, achieving a 6–8× instruction reduction with zero 256B lookup tables.

### Summary of Layer Responsibilities

| IR Layer | Preserved Semantics | Primary Optimization Mechanism | Verification Boundary |
|---|---|---|---|
| **Layer 1 (RVSDG + DecisionDag)** | Purity P0–P5, effect rows, `&view`, `requires`, `pattern enum`, structured loops | Branch scheduling, `^cold` outlining, I/O coalescing, automata lifting to SIMD/SWAR | Effect-row preservation, purity-tier legality, exhaustive domain proof |
| **Layer 2 (E-Graph IR)** | Pure alias-free `BitVec<N>` and SIMD value-flow DAGs | Rule-package equality saturation + microarchitectural cost extraction | Per-rule SMT equivalence proof (`QF_BV` / vector theory) + optional constant-time check |
| **Layer 3 (Target / LLVM Lowering)** | Selected optimal instruction/intrinsic schedule | Direct target intrinsic and machine-instruction emission | Target feature gating and ABI conformance |

---

## 4. Organization and Attachment of Rule Packages (Conceptual Draft)

Posterior superoptimization separates responsibilities cleanly across three package roles:

- **Canonical Source Package** (for example, `json_kit_neo`, `std.text.utf8`): Exports clean data structures, functions, and `pattern enum` definitions with zero hand-written architecture intrinsics.
- **Rule Package** (for example, `json_kit_neo_opt_x86_64`, `utf8_opt_x86`, `json_opt_avx2`, `json_opt_neon`): Declares its target source-package dependency and ISA predicates, and provides:
  1. Equivalence rewrite rules categorized by IR layer (Layer 1 or Layer 2), each paired with an SMT verification contract;
  2. Optional target microarchitectural cost-model weight overrides (latency, uop port throughput, register pressure);
  3. Pass entrypoints registered for `pipeline-projection` mounting.
- **Consumer Project**: References the desired rule packages in its build configuration or `pipeline-projection` manifest. The exact same `json_kit_neo` or `std.text.utf8` source compiles to target-optimal machine code on every platform without source forks or `#ifdef`-style conditional compilation.

### Rule Verification Discipline and Rejection Boundaries

Every rule submitted by an external rule package passes through a zero-trust admission gate before participating in equality saturation:

| Admission Check | Accepted Case | Rejected Case and Diagnostic Behavior |
|---|---|---|
| **Bit-exact functional equivalence** | `lhs` and `rhs` agree for every bit pattern in the input domain (`QF_BV` / vector SMT UNSAT on `lhs != rhs`) | SMT returns a concrete counterexample (e.g., an overlong UTF-8 lead byte, surrogate code point `U+D800`, or high byte `>= 0x80` mishandled by signed comparison); rule is rejected at load time |
| **Purity and trap equivalence** | Both sides satisfy the target purity tier (no newly introduced division-by-zero, OOB load, or abort) | Rule introduces an unguarded vector load past the proven `&view` boundary or an unguarded trap; rejected before saturation |
| **Optional constant-time contract** | For declarations annotated as secret-bearing, rewritten DAG contains zero secret-dependent branches or table indices | Rule replaces branchless arithmetic with a secret-indexed LUT or conditional branch; rejected under constant-time verification mode |
| **Solver budget termination** | Proof discharges within the configured SMT timeout and is cached by rule content hash | Solver timeout causes deterministic rejection (never silently assumed sound) |
| **Target ISA gating** | All target intrinsics on `rhs` belong to the rule package's declared feature predicate (e.g., `x86_64 + avx2 + bmi2`) | Rule references an instruction outside its declared ISA feature set (e.g., AVX-512 inside an AVX2 rule); rejected at validation time |

---

## 5. Initial Driving Benchmarks (Profiled Weak Spots of `packages/json_kit` at `-O3`)

Disassembly and hardware-counter profiling of the hand-written `packages/json_kit` parser compiled at `-O3` (162 KB payload, IPC 4.52, branch misprediction rate 0.04%) identified five concrete bottlenecks where declarative `json_kit_neo` and `std.text.utf8` paired with rule packages can directly outperform hand-written scalar/SWAR code:

| # | Observed Hot-Spot in Hand-Written `packages/json_kit` (`-O3`) | Posterior Superoptimization Transformation | Expected Impact |
|---|---|---|---|
| **1** | **Byte-by-byte LUT waterfall for short keys/strings** (dominating `parse_object_rec` hot core) | Lift the `JsonStringByte` `pattern enum` loop into 16B/32B SIMD vector comparisons (`vpcmpeqb`/`vpcmpgtb`) + `vpmovmskb` + `tzcnt` | 6–8× instruction reduction; zero 256B LUT memory accesses |
| **2** | **Monolithic `deserialize` code bloat and stack spill storm** (20.5 KB code size, 1,480 B stack frame; 35%+ of `decode_json_raw` samples in stack spills) | Compile field matching into a minimal `DecisionDag` key automaton + automatic `^cold` outlining + 2-register `JsonReader(cur, end)` | ~5× code-size reduction; hot loop fits cleanly inside a 32 KB L1 I-Cache |
| **3** | **Serial 3×64-bit `imul` dependency chain in SWAR integer parsing** (6%+ of total cycles in `parse_num_array_direct_fast`) | Rewrite `BitVec` digit-packing arithmetic via equality saturation into parallel `pmaddubsw` + `pmaddwd` SIMD multiply-add | Breaks serial latency chain into parallel vector reductions |
| **4** | **Redundant whitespace skipping and Reader state zeroing on compact JSON** (causing store-forwarding stalls) | Synthesize `JsonByte.ws` as `(0x100002600u64 >> b) & 1` guarded by a single fast-reject `b > 0x20`, and eliminate dead state zeroing via Layer 1 effect/I/O scheduling | Eliminates store-forwarding stalls and branch-heavy whitespace checks on compact payloads |
| **5** | **UTF-8 / UTF-16 bit concatenation and splitting (`std.text.utf8`)** | Saturate `Utf8Byte` / `Utf8CodePoint` (`.dst`) and `BitVec` `++` concatenations into `pdep`/`pext`, minimal shift-or sequences, and `vpshufb` vector validation | Matches or beats hand-tuned SIMD UTF-8 codecs from pure declarative bit-field definitions |

### Acceptance Criteria

Declaratively authored, platform-independent `std.text.utf8` and `json_kit_neo`—when compiled with their corresponding verified rule packages attached through `pipeline-projection`—must outperform the hand-written `packages/json_kit` baseline across **all three** dimensions simultaneously:

1. **Throughput** (bytes/sec on representative payloads including the 162 KB profile benchmark);
2. **Hot code size** (fitting critical parsing paths within L1 I-Cache budgets);
3. **Stack frame footprint** (eliminating register-pressure spill storms in deserialization hot loops).
