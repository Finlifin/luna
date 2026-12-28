# Proposal 0007 — Optimization Upper Bounds of BitVec and Matching Automata

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/proposal/0007-bitvec-and-matching-automata.md)

2026-12-13 · Design Analysis Draft · Code Baseline: `dev` at `517d66d5`

**The goal is for library authors to maintain a single readable semantic implementation.** Even when all external rule packages are disabled, the compiler should synthesize competitive byte classification, scanning, and fixed-width bit assembly directly from ordinary pattern matching, bit slicing, concatenation, and loops. When real workloads expose further bottlenecks, posterior rule packages can explore cross-operation decompositions and target-specific instruction combinations. At the same time, floating-point rounding accuracy, protocol error precedence, and resource delivery contracts remain explicit high-level algorithms and library specifications rather than targets for blind bit-level rewriting.

This proposal refines the [five hotspots identified in Proposal 0001](0001-posterior-superoptimization-and-rule-packages.md), adopting the [layered projection architecture of Proposal 0003](0003-pipeline-projection-ir-and-plugin-architecture.md) and the [execution boundaries of Proposal 0002](0002-meta-runtime-invoke-and-layered-execution.md). While [Matching Automata and BitVector Synthesis](../program-synthesis/matching-automata.md) establishes the general derivation theory, this document stress-tests that theory against two concrete library workloads: [std.text.utf8](../../library/std/text/utf8.fl) and [json_kit_neo](../../packages/json_kit_neo/src/lib.fl). The `neo` suffix in the package name is a generational label and has no connection to the ARM NEON instruction set.

---

## 1. Replacement Scope

To decide what library authors can safely stop hand-optimizing, we separate each problem domain into three layers: the semantic specification that belongs in library source code, the machine behavior that default compilation should achieve once general mechanisms mature, and the deeper microarchitectural or algebraic restructurings reserved for posterior rule packages.

| Source Expression Kept by Library Authors | Target Achieved by Default Compilation | Opportunities Explored by Posterior Rule Packages |
|---|---|---|
| Patterns, byte classes, valid encodings, and rejection edges | Range checks, bitsets, merged discriminants, and payload extraction, eliminating temporary enums | Shared classification across multiple predicates, target-specific lookup tables, and branch layout tuning |
| Single-step UTF-8 decoding and encoding, UTF-16 surrogate pairs, four-digit hex parsing | Length checks, shifts and concatenations, and exact-length write-back without over-writing | Joint selection of extract, deposit, or shuffle sequences across endian-aware loads and multiple outputs |
| UTF-8 validation loops | Elimination of unused code-point computations, ASCII block skipping, and finite-window validation | Synthesized lookup-table circuits, cross-chunk scheduling, and error recovery strategies |
| JSON strings, whitespace, and keywords | First-event scanning, length-based literal discrimination, and dispatch into original handler arms upon an event | Short-string vs. long-string thresholds, multi-chunk parallelism, and cross-chunk prefix scans for quotes and escapes |
| Static field sets and per-field actions | Length bucketing, shared-prefix and fixed-width comparisons, and merging of identical failure continuations | Field-order prediction, discriminating byte-position combinations, hot/cold splitting, and inlining budgets |
| Numeric lexing and radix accumulation | Shared scanning, 4-digit and 8-digit chunked reductions, and range/overflow checks | Packed multiply-add, decimal-point compaction fused with accumulation, short-number specialization, and long-number fallbacks |
| Decimal-to-float and float-to-decimal conversion rules | Selection of independently proved library algorithms, optimizing their fixed-width subgraphs | Searching high-multiply, shift, table-size, and common-value fast paths inside those algorithms |

Here, "default" describes the envelope reachable once the general mechanical pipeline matures—not a claim about every pass currently wired in the compiler. A search-based optimizer can match a hand-written kernel if and only if four conditions hold simultaneously:

1. **Candidate expressiveness:** The candidate IR and instruction vocabulary can actually represent the operations used by the hand-written kernel (including target-specific saturating arithmetic, byte shuffles, bit-extract/deposit instructions, or wide loads).
2. **Call-site preconditions:** Every precondition exploited by the hand-written kernel—such as readable tail padding, alignment, ASCII-only prefix invariants, or unobserved intermediate values—is provably satisfied at the original call site.
3. **Verifier proof power:** The equivalence checker can discharge the refinement obligation between the original source region and the candidate plan across all admissible inputs and observable outputs.
4. **Backend realization:** Downstream lowering, instruction selection, and register allocation materialize the verified plan without silently degrading it via spills, redundant moves, or unscheduled constants.

When all four conditions hold, the hand-written implementation itself lies inside the candidate space. Search then has a real path to match it and potentially surpass it through cross-call reuse, elimination of intermediate abstractions, or target-specific specialization. If any of the four conditions is missing, merely increasing search time or solver budget provides no guarantee of closing the gap.

### Separating Readable Semantics from Synthesized Plans

In idiomatic Flurry, a library author writes a clear, checked single-step decoder or classifier using native optionals (`?T`), bit slices, and pattern matching, without embedding architecture-specific lookup masks:

```flurry
-- Idiomatic semantic source: describes legal structure and rejection edges directly.
pub fn decode_hex_digit(b: u8) -> ?u8 {
    b match {
        0x30u8..=0x39u8 => b -% 0x30u8,
        0x41u8..=0x46u8 => (b -% 0x41u8) +% 10u8,
        0x61u8..=0x66u8 => (b -% 0x61u8) +% 10u8,
        _ => null,
    }
}
```

From this single definition, the compiler extracts a total map over all 256 byte values producing a validity bit and a 4-bit payload. At a call site that only checks membership, the payload computation is dead and collapses into a single range/bitset test; at a four-digit `\uXXXX` escape site, four independent invocations fuse into a multi-output bit-mapping region whose validity bits combine before the 16-bit code unit is assembled.

### What Existing Code Already Provides

An inspection of the compiler workspace at baseline `517d66d5` clarifies both the usable infrastructure and the gaps that prevent immediate cutover:

1. **The pattern-matching pipeline.** [pattern_automata](../../compiler/pattern_automata/src/decision.rs) already models `Switch`, `Bind`, `GuardCheck`, `Leaf`, and `Fail` decision-tree nodes. In [elaboration](../../compiler/fcu_elab/src/patterns.rs), `compile_match_plan_opts` constructs a [CompactMatchPlan](../../compiler/body_ir/src/match_plan.rs) on success and may return `NONE` on failure branches. [IIR lowering](../../compiler/fcu_iir/src/lower.rs) copies this plan forward, while `IirInstView::Match` in [LLVM emission](../../compiler/fcu_iir/src/llvm_emit.rs) still iterates through match arms and recursively emits pattern tests. Note that iterating arms in LLVM emission does not by itself imply that final assembly performs arm-by-arm branching—LLVM's middle-end and backend still fold simple tests—but it means the compiler is not yet driving codegen from the compiled automaton.
2. **Why we cannot switch directly to the legacy plan.** Along the current elaboration path, ordinary bit patterns encode their `pa_pat` using a synthetic tag `bitvec:<id>`, inner guards remain attached to `pat_id`, and `pa_pat` inspects only the stripped inner pattern. Meanwhile, `term_to_type_desc` describes nominal branches by variant ordinal, whereas actual bit encodings live separately in [PatternEnumLayout](../../compiler/fcu/src/fcu.rs). Before switching emission to `CompactMatchPlan`, the compiler must reconnect real bit constraints, field extraction sources, guards, and failure continuations, and formally verify equivalence with arm-by-arm evaluation. Relying on an `EXACT` flag alone is insufficient for safe replacement.
3. **The bit-mapping pipeline.** [bitvec_opt](../../compiler/bitvec_opt/src/synth.rs) already implements baseline lowering, algebraic rewrites, bounded enumeration, counterexample-guided filtering, and SAT verification. However, although it exists as a workspace member, no other compiler crate currently declares a dependency on it, and LLVM emission still lowers `BitConcat`, `BitSlice`, and related instructions directly. Furthermore, [Region](../../compiler/bitvec_opt/src/ir.rs) supports only a single output root, and its pure IR nodes cannot yet directly represent decimal multiply-add reductions or vector classification. [ProofCertificate](../../compiler/bitvec_opt/src/smt.rs) records solver statistics and digests, so reusing a proof across compilation or cache boundaries still requires either re-checking or emitting an independently replayable proof object.
4. **Existing pattern-enum and DST foundations.** [Issue 0008](../../issues/0008-pattern-enum-dst-and-superopt-roadmap.md) captures earlier roadmap notes. The codebase already contains [layout cache serialization](../../compiler/fcu_elab/src/flimg_codec.rs), [checked conversion and DST entry points](../../compiler/fcu_elab/src/exprs.rs), and cross-element emission code. However, the pointer path in `emit_pattern_enum_match_word` reads element-by-element without receiving a remaining-length parameter. For external byte slices, bounds must still be proved prior to every memory read. These findings come from direct source inspection; the historical test cases from Issue 0008 were not re-executed for this baseline audit.

---

## 2. Separating Validation, Decoding, and Write-Back via UTF-8

In [std.text.utf8](../../library/std/text/utf8.fl), bytes are already classified with `Utf8Byte`, `decode_utf8_step` matches byte-by-byte and concatenates payload slices using `++`, and `validate_utf8_raw` still includes a hand-written 8-byte ASCII bitmask fast path. Under the target design, library source should express only legal byte sequences, decoded payload fields, and error cases. When migrating single-step or multi-byte decoders to cross-element patterns, length evidence must be preserved explicitly: the matcher must never assume that four readable bytes follow an arbitrary pointer.

### Pulling Matching Conditions Back from Code-Point Concatenation

Consider a three-byte UTF-8 sequence matching the bit pattern `1110xxxx 10yyyyyy 10zzzzzz`. The decoded scalar value is formed by bit concatenation:

```text
cp = x ++ y ++ z
```

When a caller observes only validity and consumed byte length (discarding `cp` itself), any post-decoding predicate on `cp` can be pulled back into a pre-image predicate directly on the input bytes:

- The non-overlong requirement `cp >= 0x800` forces the top 4 bits `x` and top bit `y[5]` not to be all zero. When the lead byte is `0xE0` (`x = 0000`), this reduces strictly to `y[5] = 1`, meaning the second byte must be at least `0xA0`.
- The Unicode surrogate exclusion (`cp < 0xD800` or `cp > 0xDFFF`) forces `y[5] = 0` whenever the lead byte is `0xED` (`x = 1101`), meaning the second byte must be at most `0x9F`.
- Ordinary continuation bytes in all unrestricted positions remain in `0x80..0xBF`.

Applying the same pre-image derivation to every UTF-8 length yields the exact legal byte-range table defined by [RFC 3629 §4](https://www.rfc-editor.org/rfc/rfc3629.html#section-4) (all byte values in hexadecimal):

| Lead Byte | Second Byte | Additional Ordinary Continuation Bytes Required |
|---|---|---|
| `00–7F` | None | `0` |
| `C2–DF` | `80–BF` | `0` |
| `E0` / `ED` | `A0–BF` / `80–9F` | `1` |
| `E1–EC`, `EE–EF` | `80–BF` | `1` |
| `F0` / `F4` | `90–BF` / `80–8F` | `2` |
| `F1–F3` | `80–BF` | `2` |

Crucially, prefix bit shapes alone are merely structural. Bytes `0xC0`, `0xC1`, and `0xF5–0xF7` match the binary prefixes `110xxxxx` and `11110xxx` of two-byte and four-byte leads, yet must still be rejected by overlong and `cp <= 0x10FFFF` bounds. The general compiler algorithm substitutes post-decoding predicates backward along bit-slice provenance and repartitions the input byte domain into disjoint intervals or bitmasks:

```flurry
-- Readable single-step specification: validation and decoding share one source of truth.
pub struct DecodedStep {
    pub scalar: u32,
    pub len: u8,
}

pub enum Utf8StepErr {
    InvalidSequence,
    IncompleteSequence,
}

-- A caller that discards `step.scalar` and only checks `step.len` / error allows
-- the compiler to pull `cp >= 0x800` and surrogate checks back onto raw byte ranges.
pub fn check_three_byte(b0: u8, b1: u8, b2: u8) -> !Utf8StepErr DecodedStep {
    let v0 = b0'bitvec;
    let v1 = b1'bitvec;
    let v2 = b2'bitvec;
    if v1[6..8] != 0b10 or v2[6..8] != 0b10 {
        return error Utf8StepErr.InvalidSequence;
    }
    let cp: u32 = (v0[0..4] ++ v1[0..6] ++ v2[0..6]).as(u32);
    if cp < 0x800u32 or (cp >= 0xD800u32 and cp <= 0xDFFFu32) {
        return error Utf8StepErr.InvalidSequence;
    }
    DecodedStep { scalar: cp, len: 3u8 }
}
```

Because this backward substitution relies purely on bit-level provenance, the compiler can derive a specialized UTF-8 validator directly from a single-step decoder without recognizing any library or function name.

#### Minimal Complete DFA Structure

When validating only whether a complete byte string is legal UTF-8, the minimal complete DFA has **9 states** and **12 input equivalence classes**.

The 9 states partition cleanly by role:

| State Group | Count | Description |
|---|---:|---|
| Accepting boundary | 1 | Code-point boundary (initial and accepting state) |
| Ordinary continuation countdown | 3 | Expecting 1, 2, or 3 ordinary continuation bytes (`80–BF`) |
| Restricted second-byte states | 4 | Post-`E0`, post-`ED`, post-`F0`, and post-`F4` states with narrowed second-byte domains |
| Rejecting sink | 1 | Absorbing error state |

Every state is reachable from the initial state. States with different shortest completion lengths are trivially distinguishable; live states sharing the same shortest completion length are distinguished by the exact set of bytes accepted on the next transition. Merging byte values that have identical transition columns across all 9 states collapses the 256 byte values into exactly **12 equivalence classes**:

| Input Class | Hex Byte Range(s) | Semantic Role Across All 9 States |
|---|---|---|
| ASCII | `00–7F` | Complete 1-byte scalar at boundary; rejected mid-sequence |
| Continuation low | `80–8F` | Legal after ordinary leads, `ED`, and `F4`; rejected after `E0` and `F0` |
| Continuation mid | `90–9F` | Legal after ordinary leads, `ED`, and `F0`; rejected after `E0` and `F4` |
| Continuation high | `A0–BF` | Legal after ordinary leads, `E0`, and `F0`; rejected after `ED` and `F4` |
| Lead 2-byte | `C2–DF` | Starts 2-byte sequence (1 ordinary continuation required) |
| Lead `E0` | `E0` | Starts 3-byte sequence (next byte restricted to `A0–BF`) |
| Lead 3-byte ordinary | `E1–EC`, `EE–EF` | Starts 3-byte sequence (2 ordinary continuations required) |
| Lead `ED` | `ED` | Starts 3-byte sequence (next byte restricted to `80–9F`) |
| Lead `F0` | `F0` | Starts 4-byte sequence (next byte restricted to `90–BF`) |
| Lead 4-byte ordinary | `F1–F3` | Starts 4-byte sequence (3 ordinary continuations required) |
| Lead `F4` | `F4` | Starts 4-byte sequence (next byte restricted to `80–8F`) |
| Always-illegal bytes | `C0–C1`, `F5–FF` | Rejected unconditionally from every state |

#### Finite Lookbehind and Parallel Validation Conditions

Constructing the [common-suffix ambiguity state-pair graph](../program-synthesis/matching-automata.md) over the 8 live states tracks how many pairs of distinct live states can still remain indistinguishable after observing `k` consecutive bytes. Across successive steps, the number of ambiguous state pairs shrinks as:

```text
k = 0: 28 pairs  (all C(8, 2) live state pairs)
k = 1:  3 pairs
k = 2:  1 pair
k = 3:  0 pairs  (state is uniquely determined)
```

Two bytes of lookbehind are strictly insufficient: the two-byte suffix `80 80` is reachable from `E1 80 80` (which has returned to the accepting code-point boundary) and also from `F1 80 80` (which still requires one additional continuation byte). Three bytes of lookbehind eliminate all ambiguity and uniquely determine the required class of the next byte. Consequently, the compiler can mechanically synthesize a fully parallel, loop-carried-free per-position predicate. Letting `L₂`, `L₃`, and `L₄` denote the indicators for legal 2-byte, 3-byte, and 4-byte lead bytes respectively:

```text
need(i) = (L₂ ∨ L₃ ∨ L₄)[i−1] ∨ (L₃ ∨ L₄)[i−2] ∨ L₄[i−3]
bad(i)  = illegal_byte(i) ∨ (continuation(i) ≠ need(i)) ∨ bad_second(i)
```

Here:
- `illegal_byte(i)` matches `C0`, `C1`, and `F5–FF`.
- `bad_second(i)` checks the four restricted second-byte ranges immediately following `E0`, `ED`, `F0`, and `F4` from the RFC 3629 table above.
- Out-of-range lead indicators before index 0 are defined as zero; across chunk boundaries, the trailing 3 bytes of lead-byte history are carried forward into the next chunk.
- At EOF, any pending continuation requirement (`need(len)`) is rejected separately without reading past the end of the buffer.
- An all-ASCII chunk can be skipped wholesale only when zero continuation bytes are pending on entry to that chunk.

Once these boolean relations are derived mechanically, posterior search can decompose them into nibble-indexed lookup tables and adjacent-byte comparisons, as demonstrated in the [Keiser and Lemire lookup algorithm](https://arxiv.org/abs/2010.03090) and experimentally analyzed in [Proposal 0008](0008-simd-superoptimization.md).

### Outputs Determine What Else Must Be Computed

Whether a transformation is semantics-preserving depends strictly on what the caller observes:

- **Exact error reporting.** Consider the input `41 E1 80 41`. The parallel validator detects the violation at byte index 3 (`0x41` where a continuation was expected), whereas the malformed UTF-8 unit begins at byte index 1 (`0xE1`). To recover exact error coordinates without slowing down the valid fast path, the compiler or runtime falls back to scalar decoding from the most recent known valid code-point boundary—and across chunk boundaries, from the start of any incomplete sequence carried into the failing chunk. Note that entry points currently differ in observable diagnostics: `validate_utf8_raw` maps every single-step failure uniformly to `InvalidByte(i, 1)`, whereas [builtin.text.validate_utf8](../../library/builtin/text/utf8.fl) reports length `2` on `41 E1 80 41` and distinguishes truncated inputs with `IncompleteSequence`. Optimization must preserve each entry point's existing observable contract; unifying diagnostics across entry points is an explicit library decision, never an incidental optimizer side effect.
- **Decoding and encoding.** A code-point iterator consumes both the scalar value and the byte stride, so payload extraction cannot be dead-code eliminated. When four bytes are arranged in logical big-endian order `b0 ++ b1 ++ b2 ++ b3`, the payload bits correspond to the extraction mask `0x073F3F3F`, and encoding reverses this by depositing payload bits and OR-ing the fixed prefix `0xF0808080`. On little-endian architectures, loading a `u32` directly reverses byte order, so cost comparisons between shift-and-mask sequences and BMI2 (`PEXT`/`PDEP`) candidates must account for byte swaps, validation, constant materialization, and memory traffic rather than pricing the entire decode as a single instruction. On write-back, an encoder returning length 3 must not speculatively write byte 4 without explicit proof—even if the destination slice happens to have 4 writable bytes—because callers may observe untouched tail memory.
- **Hexadecimal escapes and UTF-16 surrogate pairs.** For four-digit `\uXXXX` parsing, the optimizer should first synthesize a 256-entry `(valid, value)` map for `decode_hex_digit`, run four independent lanes, and concatenate the four 4-bit nibbles while returning `null` if any lane is invalid. For UTF-16 surrogate pairing, the synthesized plan must preserve both `u32` upper-bound checks, the high-before-low surrogate ordering, the 20-bit concatenation, and the `+ 0x10000` offset. Truncating bit width alone never substitutes for range validation.

---

## 3. Testing Use-Site Synthesis on JSON

JSON parsing and serialization expose a second critical dimension: the same lexical declaration is consumed by multiple operations with completely different observational requirements, and unsafe encoding assumptions in library code can silently invalidate compiler synthesis.

### Eliminating Invalid Encoding Assumptions First

In [grammar.fl](../../packages/json_kit_neo/src/grammar.fl), five conversion helpers directly `transmute` raw input bytes or words into pattern enums. Expanding all declared constants and bitfields reveals that none of these five types covers the full bit-width domain:

| Pattern Enum | Underlying Width | Distinct Legal Bit Patterns | Total Bit-Width Domain | Example Uncovered Input |
|---|---:|---:|---:|---|
| `JsonByte` | 8 bits | 187 | 256 | Unlisted ASCII byte |
| `JsonStringByte` | 8 bits | 162 | 256 | `'A'` (`0x41`) |
| `JsonEscapeByte` | 8 bits | 137 | 256 | Non-escape ASCII byte |
| `JsonDelimByte` | 8 bits | 135 | 256 | Ordinary letter or digit |
| `JsonKeyword4` | 32 bits | High-bit-1 words + 3 constants | 2³² | Arbitrary ASCII 4-byte word |

For example, the ordinary uppercase letter `'A'` (`0x41`) does not belong to the valid domain of `JsonStringByte`. Transmuting an arbitrary byte into `JsonStringByte` and relying on a wildcard match arm violates the [valid construction requirements of BitVec conversions](../program-synthesis/bitvec-algebra.md#type-conversions-as): an optimizer assuming enum inhabitants always satisfy their declared domain is legally entitled to treat the wildcard arm as unreachable.

Instead, library code should either perform a checked `try_from` conversion or match directly on a raw byte/bit view, letting each consumer define the meaning of a non-match (continue scanning in a string vs. reject in an escape):

```flurry
-- Rejected pattern (unsound domain assumption):
-- Transmuting an arbitrary u8 into a partial pattern enum violates inhabitant invariants
-- even if a later `match` expression includes a `_` fallback arm.

-- Valid pattern: checked raw byte classification at the consumer boundary,
-- letting the compiler fuse acceptance checking and dispatch per use site.
pub enum StringEvent {
    content,
    control,
    quote,
    backslash,
}

pub fn classify_string_byte(b: u8) -> StringEvent {
    b match {
        0x00u8..=0x1Fu8 => StringEvent.control,
        0x22u8 => StringEvent.quote,
        0x5Cu8 => StringEvent.backslash,
        _ => StringEvent.content,
    }
}
```

When acceptance checking and subsequent dispatch are fused per use site, the checked entry point incurs zero double classification. Keyword matching should likewise be expressed as logical byte sequences rather than raw little-endian `u32` constants paired with host-endian loads, eliminating endianness bugs in `JsonKeyword4`. Whenever changing a public helper's return type from an unchecked value to `?T` or `!E T`, callers must be migrated together with the signature.

### The Same Declaration Produces Different Machine Plans

Benchmark comparisons must include the real fast paths already present in legacy libraries. In [json_kit/src/reader.fl](../../packages/json_kit/src/reader.fl), `scan_string_clean_end` already deploys a 64-byte SIMD scan alongside 32-byte and 16-byte short paths; [json_kit/src/writer.fl](../../packages/json_kit/src/writer.fl) combines whole-word scans with target-specialized write routines. Merely eliminating the lookup tables in [json_kit/src/luts.fl](../../packages/json_kit/src/luts.fl) does not prove parity with the legacy package. Furthermore, the legacy short-string writer's same-page address check does not by itself prove that an entire wide read falls inside an initialized object; fair comparisons must align exact readable ranges and writable headroom.

Even when consumers share the same underlying JSON grammar definitions, their distinct observational requirements produce completely different optimal machine plans (all byte sets in hexadecimal):

| Consumer | Exact Observable Requirement | Synthesizable Implementation |
|---|---|---|
| `skip_ws` | First index whose byte is not in `{09, 0A, 0D, 20}` | Short-circuit check `b > 32`, followed by bitset membership on the remaining range. Writing `0x100002600 >> b` directly requires proving the shift amount is in bounds (or bounding and masking the shift count); see [LLVM `lshr` semantics](https://llvm.org/docs/LangRef.html#lshr-instruction) |
| `is_json_digit` | Whether a single byte lies in `30–39` | Unsigned wrap-around subtraction `b -% 0x30 <= 9`. For nonzero digits (`31–39`), substitute `b -% 0x31 <= 8` |
| [read_json_str](../../packages/json_kit_neo/src/reader.fl) | First byte that is `"` (`22`), `\` (`5C`), or `< 20`, plus its event category | Unsigned range comparison and equality tests compressed into a bitmask, extracting the lowest set bit. Both high bytes (`>= 80`) and ordinary ASCII continue; signed `< 32` comparisons are illegal because they misclassify high UTF-8 bytes as control characters |
| [write_json_str](../../packages/json_kit_neo/src/writer.fl) | Emit plain slices and each escape sequence in exact source order | Reuses the same stop predicate; processing multiple hits per chunk requires the full event mask rather than only the first set bit. Control bytes also retain their low-bit payload for `\u00XX` or short-escape formatting |
| `from_slice` | Validate full-slice UTF-8 before parsing any JSON | May share read-only byte classification work, but if invalid JSON appears near the start and invalid UTF-8 appears near the end, the entry point must still deliver `InvalidUtf8` first without committing earlier allocations or JSON errors |

#### Preserving Borrowing, Allocation, and Failure Observability

On the unescaped read path, synthesis must preserve zero-allocation borrowing of the original input slice; encountering a backslash transfers control to escape decoding at that exact byte offset. On the write path, the optimizer may accelerate finding the next escape event, but it must preserve `reserve` calls, append order, already-written prefix bytes on error, and resource cleanup. Altering allocation counts, external writer invocation counts, or partial-failure visibility requires an explicit library-level contract—an algebraic effect row alone does not authorize batching or reordering side effects.

### A Local Problem with a Provable Optimum

Consider a target template providing two 16-entry nibble lookup tables `H` (indexed by high nibble `b >> 4`) and `L` (indexed by low nibble `b & 0x0F`), testing membership by:

```text
hit(b) = (H[b >> 4] & L[b & 0x0F]) ≠ 0
```

Each bit position `k` in the 8-bit table entries activates a subset of rows `R_k ⊆ {0..15}` in `H` and a subset of columns `C_k ⊆ {0..15}` in `L`. On the `16 × 16` byte matrix, bit `k` covers exactly the Cartesian rectangle `R_k × C_k`. Finding the minimum number of flag bits therefore reduces cleanly to the **minimum rectangle cover** (biclique cover) of the predicate's true cells using rectangles that contain zero false cells.

Applying this reduction to JSON byte classes gives exact provable bounds:

| JSON Byte Class | True Cells (Hex) | Minimal Rectangle Decomposition | Fooling Set Witness | Exact Minimum Bits |
|---|---|---|---|---:|
| String stop set | `00–1F`, `22`, `5C` | Rows `{0,1} × {0..F}`, `{2} × {2}`, `{5} × {C}` | `{00, 22, 5C}` (all cross-corners false) | **3** |
| Whitespace | `09`, `0A`, `0D`, `20` | `{0} × {9,A,D}`, `{2} × {0}` | `{09, 20}` (`00` and `29` false) | **2** |
| ASCII digits | `30–39` | `{3} × {0..9}` | `{30}` | **1** |

Specifically, for the string stop set, take the three true cells `00`, `22`, and `5C`. Any single rectangle containing two of them must also contain their cross-corners (`02`/`20`, `0C`/`50`, or `2C`/`52`), every one of which is a false cell. Hence these three cells form an independent fooling set of size 3, proving that this template requires **exact minimum 3 bits**.

A mechanical generator can construct candidate covers by grouping identical rows or columns, while posterior search can explore sharing flag bits across multiple predicates, complementing outputs, or adding arithmetic preprocessing. Importantly, this lower bound applies strictly to the two-table `H & L != 0` template: direct comparison instructions may still be cheaper on a given CPU.

As shown in [Proposal 0008's SIMD superoptimization experiments](0008-simd-superoptimization.md), enriching the template with unsigned maximum and equality comparison breaks the two-table model and solves the JSON string stop set with a **single** lookup table. Likewise, UTF-8 validation admits a three-table adjacent-byte classification that can be verified against the scalar DFA for arbitrary-length inputs.

### From First-Event Scanning to Full Structural Indexing

Accelerating scans inside individual strings is well served by first-event matching. However, reaching a [simdjson-style structural index](https://arxiv.org/abs/1902.08318) across an entire JSON document requires carrying cross-string state across chunk boundaries:

- Backslash-run parity (distinguishing an escaped quote from a real closing quote),
- Escaped-quote cancellation,
- In-string vs. outside-string mode bit, and
- Structural token boundary detection at chunk starts.

Chunk transfer functions for these states can be implemented with carryless/prefix operations. Even with a structural index, the original parser still owns escape sequence validation, nesting limits, depth tracking, type conversion, error precedence, and ordered object construction. Structural indexing also introduces index buffer memory overhead and a mandatory first scan pass, which can hurt latency when streaming a single value from a large buffer.

#### Fixed-Schema Key Dispatch

Static struct deserialization exposes a separate high-value opportunity. When derived codecs supply a finite mapping `field_name -> action`, the compiler can mechanically synthesize a decision tree partitioned by:

1. Byte length,
2. Shared prefix elimination, and
3. Most discriminating byte positions,

followed by a final full-equality check on the remaining bytes. Escaped JSON keys such as `"\u0061"` must normalize and land on the exact same field action as `"a"`. The compiler may also generate a speculative fast path for the common field order; on mismatch, execution must resume general dispatch from an uncommitted point, preserving duplicate-key, unknown-key, missing-field, and partially-initialized-field cleanup policies.

Currently, [legacy deriving](../../packages/json_kit/src/deriving.fl) provides grouped fixed-width key helpers, whereas [json_kit_neo/src/codec.fl](../../packages/json_kit_neo/src/codec.fl) primarily implements protocols for scalars, strings, optionals, and `Vec`. The struct deriving capabilities outlined in [Proposal 0005 §4.2](0005-cooperative-async-control-chain-and-1m-concurrency.md) must be completed first. Dynamic DOM parsing lacks a static field set and cannot be used as evidence that fixed-schema key dispatch meets its target.

---

## 4. Testing Where Algorithms Are Still Required with `fast_num`

Numeric parsing and formatting draw a sharp boundary between transformations that bit-level synthesis can discover automatically and mathematical algorithms that must remain explicit library code.

### Eliminate Redundant Scans First

In [json_kit_neo/src/dom.fl](../../packages/json_kit_neo/src/dom.fl), parsing a JSON number currently scans the same bytes repeatedly: `scan_number_span` runs first to determine the JSON value kind, then `read_int` or `read_f64` calls `scan_number_span` a second time, and finally [fast_num](../../packages/fast_num/src/lib.fl) parses the digits again from the start. If integer parsing overflows, the code may fall back to floating-point parsing and scan yet again. Optimizing an individual multiply instruction cannot erase redundant full-token passes.

The library should instead share a single high-level scan summary recording:
- Start and end offsets of the full numeric token,
- Sign indicator,
- Integer and fractional digit sub-spans,
- Exponent sign and digit sub-span, and
- Necessary truncation flags for oversized significands.

Skip-only paths compute no numeric value at all; numeric-read paths fuse lexical state tracking with digit accumulation over the same single pass while retaining the raw byte span for exact re-reads on hard floating-point cases. The compiler may deduplicate equivalent scans only when the underlying input slice is provably immutable and unaliased between calls; it must never speculate that two arbitrary pointer-based calls read identical bytes.

Lexical legality follows [RFC 8259 §6](https://www.rfc-editor.org/rfc/rfc8259.html#section-6), while error priority is fixed by the library entry point. For example, if an input begins with an overflowing integer prefix followed by a malformed exponent (`999999999999999999999999e+`), `scan_number_span` must still reject the syntax error first. A fast path may latch an overflow flag internally and defer reporting it until syntax and target type are resolved, updating the reader cursor only at the original semantic commit point.

### Deriving Chunked Multiply-Add from Digit-by-Digit Accumulation

For validated decimal digit strings, represent each chunk as a pair `(n, v)` where `n` is the digit count (explicitly preserving leading zeros) and `v` is the exact integer value. Concatenation forms an associative monoid:

```text
(n, a) ⊗ (m, b) = (n + m, a × 10^m + b)
```

Over exact mathematical integers, left-associative digit-by-digit accumulation and balanced tree reduction expand to the exact same base-10 polynomial. For an 8-digit chunk, a three-level parallel reduction tree computes:

1. Four 2-digit values (each bounded in `[0, 99]`),
2. Two 4-digit values (each bounded in `[0, 9999]`), and
3. One 8-digit value (bounded in `[0, 99999999]`).

Once the radix, chunk width, and digit value ranges are known, the compiler can mechanically generate scalar or SWAR (whole-word parallel) chunked reduction candidates.

#### Checked Overflow and Formatting Inversion

For checked accumulation testing `a × B + b <= limit` (where `B = 10^m`):

1. First verify `b <= limit`, and
2. Verify `a <= floor((limit - b) / B)`, ensuring the intermediate integer width can represent `B` without wrap-around.

When parsing signed integers via unsigned magnitude accumulation, the negative magnitude bound must admit the minimum signed integer (`|MIN| = MAX + 1`). If an API contract specifies reporting the exact byte offset of the first overflowing digit, an overflowing chunk falls back to digit-by-digit execution over that single chunk to pinpoint the exact index.

Posterior search can explore SIMD vector multiply-add, decimal-point compaction, and parallel processing of independent numbers. Note that the two-stage packed multiply-add sketched in Proposal 0001—combining adjacent digits by factors of `10` and `100`—still leaves two 4-digit halves requiring a final `10000` merge. Every such candidate must verify digit preconditions, lane ordering, sign extension, saturation behavior, and intermediate bit widths.

In the reverse direction, integer formatting can invert chunked accumulation using fixed-width quotient-remainder decomposition and mechanically generated two-digit lookup tables, while strictly preserving leading-zero suppression on the most significant group, negative sign placement, the zero value `"0"`, and exact destination write bounds.

### Bounding a Rule's Applicability Domain with a Counterexample

Consider the 64-bit SWAR helper [swar_non_digit_mask8](../../packages/fast_num/src/lib.fl), where the lowest-address byte occupies the least significant 8 bits of `w` and all additions wrap modulo 64 bits:

```text
x = w xor 0x3030303030303030
m = ((x + 0x7676767676767676) or x) and 0x8080808080808080
```

Let `r` be the exact byte-by-byte specification mask whose high bit in each byte is `0x80` if and only if that byte is not an ASCII digit (`0x30..0x39`), and `0x00` otherwise. Querying Z3 (`QF_BV`) across all 2⁶⁴ possible 64-bit words produces the following exact truth table:

| Candidate Theorem | Z3 Verdict & Counterexample |
|---|---|
| Lowest set bit of `m` equals lowest set bit of `r` (including both zero) | **Holds** (`unsat`) |
| All set bits of `m` equal all set bits of `r` (`m == r`) | **Fails** (`sat`). Input bytes `FF 39 30 30 30 30 30 30` yield `m = 0x8080`, `r = 0x80` |
| After clearing the lowest set bit, the second set bit always matches | **Fails** (`sat`). The same counterexample `FF 39 30 30 30 30 30 30` distinguishes them |
| Given that the first non-digit is `.` (`0x2E`), the second set bit matches | **Holds** (`unsat`) |
| Given that every byte in `w` is ASCII (`(w & 0x8080808080808080) == 0`), `m == r` | **Holds** (`unsat`) |

The failure mechanism is cross-byte carry propagation. After XORing with `0x30`, ASCII digits map to `0x00..0x09` and the decimal point `0x2E` maps to `0x1E`; adding `0x76` produces at most `0x94 < 0x100`, so neither digits nor `.` ever generate a carry into the next higher byte. An arbitrary non-digit such as `0xFF` (`x = 0xCF`) sets its own high bit accurately, yet `0xCF + 0x76 = 0x145` carries `1` into the next lane. If the next byte is `'9'` (`x = 0x09`), `0x09 + 0x76 + 1 = 0x80`, spuriously flagging `'9'` as a non-digit.

The two fast paths in `fast_num` that apply `blsr64` to locate a second non-digit check first that the first non-digit is a decimal point, thereby discharging the local precondition in row 4 of the table. However, proving this bit formula does not prove correctness of the entire floating-point parser. Storing the rewrite rule tagged with its exact domain precondition ("first set bit always matches" or "second set bit matches given first non-digit is `.`") makes it safely reusable across arbitrary libraries.

### What Cannot Be Handed to Bit Rewriting

As outlined in [Performance Patterns](../style/performance-patterns.md), high-throughput decimal floating-point conversion relies on mathematical algorithms such as Eisel–Lemire parsing and Schubfach formatting. While platform-specific intrinsics can be factored out of library source, the mathematical core—power-of-ten scaling, interval enclosure, midpoint tie-breaking, and shortest decimal generation—must remain explicit and readable.

Any fast path for decimal-to-binary64 parsing must prove that the entire interval of possible real values represented by the input falls strictly within a single IEEE-754 rounding interval; whenever the interval straddles a rounding midpoint, execution must fall back to an exact algorithm capable of inspecting all input digits. Similarly, float formatting must independently specify round-trip validity, shortest length, tie-breaking rules, and final ASCII spelling (see [Number Parsing at a Gigabyte per Second](https://arxiv.org/abs/2101.11408) and the [Schubfach/Dragonbox interval derivation](https://fmt.dev/papers/Dragonbox.pdf)).

#### Concrete Rounding-Boundary Counterexample

Consider the two decimal strings:

```text
a = "1.00000000000000011101"
b = "1.00000000000000011103"
```

After retaining the first 19 significant digits, both inputs produce the identical 19-digit truncated significand, the identical decimal exponent, and a non-zero discarded tail. Yet they lie on opposite sides of the exact binary64 halfway point between `1.0` and `1.0 + 2⁻⁵²`:

```text
midpoint = 1 + 2⁻⁵³ = 1.00000000000000011102230246251565404236316680908203125
a < midpoint  ⇒  round-to-nearest-even must return 1.0
b > midpoint  ⇒  round-to-nearest-even must return 1.0 + 2⁻⁵²
```

Source inspection shows that `scan_f64_mantissa` in [builtin.text.parse_f64](../../library/builtin/text/parse.fl) discards the distinguishing tail information for `a` and `b`, and the tail of `fast_num.parse_f64_slow` delegates to that same entry point. Therefore, neither cloning a legacy implementation nor checking round-trip conversion on formatted floats is sufficient to establish correctly rounded parsing: an independent high-precision reference oracle is mandatory. (This finding is established by mathematical counterexample and source inspection; no Flurry binary was executed for this check.)

---

## 5. Which Optimizations Are Worth Doing First

Before prioritizing backend engineering effort, lexical shape statistics were recomputed over five JSON corpora located in the local workspace directory `tmp/json_bench/data`. These numbers describe **input distributions**, not compiler benchmark timings. Because the sample files are not committed to the repository, the first 12 hexadecimal digits of each file's SHA-256 digest are listed to identify the exact corpus.

| File (`.json` omitted) | SHA-256 Prefix | Keys `<= 8 B` | String Prefixes `>= 32 B` | Full 32 B Block Coverage in Prefixes | Digit Runs `>= 8` Digits | Full 8-Digit Block Coverage in Runs |
|---|---|---:|---:|---:|---:|---:|
| `orders` | `e94eb03f3f28` | 100.0% | 50.0% | 62.6% | 8.3% | 19.3% |
| `complex_api` | `879333998ba2` | 85.0% | 29.4% | 54.1% | 26.6% | 40.6% |
| `canada_geo` | `c8d64063c7e2` | 75.0% | 0.0% | 0.0% | 48.0% | 49.6% |
| `pretty_events` | `84a97c53c537` | 74.9% | 0.0% | 0.0% | 27.2% | 38.5% |
| `deep_ast` | `8ae5eb49269a` | 24.0% | 2.6% | 8.7% | 38.4% | 66.3% |

Measurement definitions:
- All lengths are raw byte counts.
- Object keys exclude their enclosing quotes.
- Non-key string prefixes extend up to the first backslash or closing quote.
- Digit runs are maximal contiguous digit sequences outside strings (integer, fractional, and exponent digit runs counted separately).
- Length-threshold percentages are computed by occurrence count.
- Block coverage at width `W` is defined as:

```text
coverage(W) = (Σ floor(len / W) × W) / (Σ len)
```

Block coverage estimates only the fraction of bytes that can be consumed by full `W`-byte loop iterations. A `0.0%` coverage figure does **not** mean SIMD is ineffective: short strings can still terminate on the very first legal wide read when tail headroom permits.

### Prioritization Implications

The distribution supports investing in **both** short-key fast paths and long-string block scans:
- Four of the five datasets have 74.9%–100.0% of keys at `<= 8` bytes, making fixed-width short-key dispatch directly impactful.
- `orders` and `complex_api` have over half of their unescaped string prefix bytes covered by full 32-byte blocks (`62.6%` and `54.1%`).
- On `orders`, short-number per-call latency should be tracked explicitly since only `8.3%` of digit runs reach 8 digits.
- On `canada_geo`, nearly half of digit runs reach 8+ digits (`48.0%`), so eliminating redundant numeric scans should be quantified before micro-optimizing digit folding.

Even when a single kernel speeds up by a factor of `s`, if it accounts for fraction `f` of total package runtime and everything else remains unchanged, Amdahl's Law caps whole-package speedup at:

```text
S_total = 1 / (1 − f + f / s)
```

Historical profiles, instruction counts, and code-size targets from Proposal 0001 must therefore be re-measured on real builds rather than extrapolated from input byte proportions.

---

## 6. Recommended Delivery Order

Implementation should proceed in five vertically verifiable stages, each delivering reusable compiler capability rather than library-specific special cases:

1. **Wire checked byte classification.** Verify rejection, branch selection, and extracted payloads across all 256 inputs against linear arm-by-arm matching on `decode_hex_digit`, JSON whitespace, JSON digits, and JSON string stop sets. Eliminate unsound `transmute` construction of partial pattern enums first. Reconnect `CompactMatchPlan` to real bit encodings, guards, and failure continuations, falling back to the original pattern tests wherever exactness is not yet proved. Validate on the real sysroot across cold and warm caches as well as independent user-defined types with different names and bit encodings.
2. **Wire pure bit-mapping regions.** Extract pure bit regions from validated IIR while patterns, loops, and bit operations are still intact, extending `Region` to carry a validity bit plus multiple payload outputs while preserving evaluation and write-back boundaries. Route verified plans back into real LLVM emission, accepting `parse_hex4_bytes`, UTF-16 surrogate pairs, and UTF-8 decoding/encoding first. Inspect both LLVM IR and target assembly to confirm substitution actually fired, and test fallback behavior under forced budget exhaustion and disabled target features.
3. **Lift first-event and finite-window scans.** Use the same general lifting mechanism to synthesize string read/write scanning, whitespace skipping, and ASCII block skipping before accepting full chunked UTF-8 validation. Test every byte position before and after chunk boundaries, tail truncation, cross-chunk misordering, page boundaries, zero-length slices, long backslash runs, slice borrow identity, and failing custom allocators. Compare first error and cursor position per entry point, and compare the full observable output buffer on write paths.
4. **Lift digit reductions and static field dispatch.** Prove lexical syntax, numeric value, overflow behavior, and cursor updates before running differential tests across integer boundaries, extreme exponents, rounding midpoints, negative zero, subnormals, escaped keys, out-of-order keys, and duplicate fields. Preserve real runtime-dependent allocator parameters, error rows, and Drop cleanup. Validate floating-point parsing and formatting independently against a high-precision oracle.
5. **Add posterior rule packages driven by measured gaps.** Search for candidates offline on real hotspots. Rules must match strictly by normalized semantic mapping and preconditions—never by library or function name. Tier 0 declarative data suffices for the early stages. Note that while [FLV1](../../compiler/comptime_runtime/src/flat_value.rs) and bounded-step VM calls via [invoke_fn](../../compiler/comptime_vm/src/runtime_invoke.rs) already exist, they must not be conflated with a fully wired Proposal 0002 WASM backend or Proposal 0003 plugin projection. Custom search strategies submit candidates via versioned snapshots that the compiler independently re-verifies.

### Proof Caching, Selection Caching, and Register-Pressure Guards

Correctness caching and performance selection caching must remain strictly separate:

| Cache Layer | Required Key Components | Verification / Fallback Policy |
|---|---|---|
| **Rule Proof Cache** | Rule content, normalized region, IR version, observational projection, valid domain, memory/behavioral preconditions, bit width, endianness, instruction semantics, verifier version | Theorem checked at rule load; preconditions checked at application; combined plan and target lowering verified again before emission |
| **Selection Cache** | Proof cache key + target CPU features, rule-package hash, cost model, search budget, profile digest | Search failure, solver timeout, or negative cost delta unconditionally retains the existing legal baseline code |

Proposal 0001 also highlights compressing the JSON `Reader` into two registers and shrinking stack frames. Within local intervals where the `base` pointer is provably unobserved, codegen can keep only `cur` and `end` live in registers, resynchronizing `base` on demand before alias-visible calls, returns, or error paths. Final register allocation, cold-path outlining, cross-function inlining, and stack-slot reuse belong to downstream passes. Cost models must check post-register-allocation impact so that saving one local bit instruction never introduces extra stack spills.

### How to Decide When Hand-Written Implementations Can Be Deleted

Retiring a hand-written library fast path requires controlled, apples-to-apples evidence under identical input contracts, target features, and optimization levels. Benchmark four configurations side by side inside the same call harness:

| Configuration | Purpose in Evaluation Matrix | Required Equivalence Evidence |
|---|---|---|
| 1. Readable scalar baseline | Establishes ground-truth functional semantics and unoptimized cost floor | Reference oracle for all observable outputs, errors, and memory accesses |
| 2. Default mechanical optimization only | Measures what general compiler synthesis achieves with zero external rule packages | Confirmed substitution in emitted IR and target assembly |
| 3. Mechanical + posterior rule packages | Measures marginal benefit of offline/domain search rules on held-out workloads | Replayable proof verification + non-regressing cost gate |
| 4. Legacy hand-written implementation | Establishes current peak baseline before any code deletion | Aligned preconditions (same readable bounds, validation, and allocation policy) |

Compare domains separately: UTF-8 validation/decoding, JSON from `str` vs. byte slices, typed deserialization vs. DOM parsing, and reading vs. writing. Gains obtained by omitting validation, switching owned strings to borrowed slices, or removing field-handling features must never be credited to instruction optimization.

Every evaluation report should record:
- Cycles per byte (sustained throughput),
- Short-input per-call latency,
- Whole-package throughput,
- Hot code size and constant-table footprint,
- Stack frame size and spill memory accesses,
- Allocation count, and
- Cold compile time alongside warm cache-hit cost.

Report multi-run distributions broken down by target architecture and input family, and verify posterior rule selection on held-out workloads that were not used during offline search. The Proposal 0001 objective—winning across throughput, code size, and stack frame footprint—remains the full acceptance bar. At a minimum, no hand-written kernel should be deleted until the replacement proves contract equivalence, demonstrates an active end-to-end codegen path, and quantifies any remaining performance gap.

---

## Appendix: Reproducible Experiments

The following three experiments are independent and run under Python 3 from the repository root. The second requires Z3's Python bindings (`z3-solver`), and the third requires the local sample directory noted in Section 5. These scripts check mathematical models and input distributions only.

<details>
<summary>Enumerate canonical UTF-8 encodings for all Unicode scalar values, loop complete codewords back to the root, and merge identical transition rows bottom-up. Expected output: 9 rows, 12 column classes, and state-pair counts 28, 3, 1, 0 across rounds 0–3.</summary>

```python
from itertools import combinations

root = {}
for cp in range(0x110000):
    if 0xd800 <= cp <= 0xdfff:
        continue
    node, bs = root, chr(cp).encode("utf-8")
    for b in bs[:-1]:
        node = node.setdefault(b, {})
    node[bs[-1]] = root

rows = [None, (1,) * 256]  # State 0 accepts, state 1 rejects.
def intern(node):
    row = [1] * 256
    for b, child in node.items():
        row[b] = 0 if child is root else intern(child)
    key = tuple(row)
    if node is root:
        rows[0] = key
    elif key not in rows:
        rows.append(key)
    return rows.index(key)

intern(root)
print(len(rows), len(set(zip(*rows))))
pairs = {pair for pair in combinations(range(len(rows)), 2) if 1 not in pair}
for k in range(4):
    print(k, len(pairs))
    pairs = {tuple(sorted((p, q))) for a, b in pairs for p, q in zip(rows[a], rows[b])
             if p != q and 1 not in (p, q)}
```

</details>

<details>
<summary>Query Z3 counterexamples in the exact row order of Section 4's SWAR table. Expected output: unsat, sat, sat, unsat, unsat.</summary>

```python
import z3 as z

w = z.BitVec("w", 64)
x = w ^ 0x3030303030303030
high = 0x8080808080808080
m = ((x + 0x7676767676767676) | x) & high
bs = [z.Extract(i + 7, i, w) for i in range(0, 64, 8)]
r = z.Concat(*[z.If(z.UGT(b - 48, 9), z.BitVecVal(128, 8), z.BitVecVal(0, 8))
               for b in reversed(bs)])

def first(a):
    return a & -a

def second(a):
    return first(a & (a - 1))

dot = z.Or(*[z.And(first(r) == (128 << (8*i)), b == 46) for i, b in enumerate(bs)])
for claim in (first(m) == first(r), m == r, second(m) == second(r),
              z.Implies(dot, second(m) == second(r)), z.Implies((w & high) == 0, m == r)):
    solver = z.SolverFor("QF_BV")
    solver.set(timeout=6000)
    solver.add(z.Not(claim))
    print(solver.check())
```

</details>

<details>
<summary>Recompute Section 5's lexical distributions. The regex counts tokens only after json.loads validates each UTF-8 sample.</summary>

```python
import hashlib
import json
import re
from pathlib import Path

token = re.compile(rb'"((?:[^"\\]|\\.)*)"[ \t\r\n]*(:)?|(-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?)')
for name in ("orders", "complex_api", "canada_geo", "pretty_events", "deep_ast"):
    data = Path("tmp/json_bench/data", name + ".json").read_bytes()
    json.loads(data.decode("utf-8"))
    keys, prefixes, runs = [], [], []
    for match in token.finditer(data):
        s, colon, num = match.groups()
        if num is not None:
            runs.extend(map(len, re.findall(rb"\d+", num)))
        elif colon:
            keys.append(len(s))
        else:
            prefixes.append(len(s.split(b"\\", 1)[0]))
    def pct(n, d):
        return f"{100*n/d:.1f}%" if d else "-"
    print(name, hashlib.sha256(data).hexdigest()[:12],
          pct(sum(k <= 8 for k in keys), len(keys)),
          pct(sum(p >= 32 for p in prefixes), len(prefixes)),
          pct(sum(p // 32 * 32 for p in prefixes), sum(prefixes)),
          pct(sum(r >= 8 for r in runs), len(runs)),
          pct(sum(r // 8 * 8 for r in runs), sum(runs)))
```

</details>
