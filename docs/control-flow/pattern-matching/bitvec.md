# BitVector Patterns

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/control-flow/pattern-matching/bitvec.md)

## Introduction

A **BitVector pattern** partitions a contiguous sequence of bits into an ordered sequence of typed and constant segments using a fixed radix prefix (`0b`, `0o`, or `0x`). Each segment is either a literal bit pattern, a compile-time constant expression `<expr>`, or a width-typed sub-pattern `(pattern : expr)`.

BitVector patterns match **only `BitVec` values** in ordinary value matching (with a dedicated representation-pattern contract for `enum` layouts). Every segment occupies its own distinct slice of bits from most-significant to least-significant: a binding segment consumes bits of its own and does **not** alias or rename the preceding segment.

---

## Grammar

```text
bit_vec_bin_pattern -> 0b segment+
bit_vec_oct_pattern -> 0o segment+
bit_vec_hex_pattern -> 0x segment+

segment -> id
         | integer
         | <expr>
         | (pattern : expr)
```

`pattern` and `expr` follow Flurry's global grammar, with type expressions written as `expr`. The prefix `0b`, `0o`, or `0x` chooses binary (1 bit per digit), octal (3 bits per digit), or hexadecimal (4 bits per digit) radix for literal segments, followed by one or more juxtaposed `segment` items.

---

## Formal Specification

### Scrutinee Applicability

- **Ordinary value matching:** The scrutinee must have type `BitVec` (for instance, `BitVec<N>` or a value viewed via `'bitvec`). Matching a BitVector pattern against any non-`BitVec` runtime value—such as a plain integer `u32` without `'bitvec`—is a **static compile-time error**.
- **Enum representation patterns:** `enum` declarations with `^attrs.layout.base_type(...)` use their own dedicated base-type exemption and overall width contract (see [Enums](../../type/user-defined-types/enums.md)). That exemption applies exclusively to enum representation patterns and does **not** grant ordinary integers an implicit bit view.

### Segments and Bit Order

A BitVector pattern consists of one or more segments written **from most-significant bit (MSB) on the left to least-significant bit (LSB) on the right**:

1. **Literal segment (`integer` / `id`):** A fixed bit constraint interpreted in the pattern's radix (`0b`, `0o`, or `0x`)—for example, `10000010` or `10` in binary, or `FF` in hexadecimal. Each digit contributes `1`, `3`, or `4` bits respectively.
2. **Compile-time segment (`<expr>`):** A fixed bit constraint computed at compile time. Both the segment's exact bit width and its expected bit value must be statically determined.
3. **Typed sub-pattern segment (`(pattern : expr)`):** Slices out a sub-range of bits whose width is given by the type expression `expr` (which must have a statically known size/width), and then matches that sliced value against the inner `pattern` (most commonly a binding identifier or wildcard `_`).

#### Width Sum and Binding Rules

- The **total width** of a BitVector pattern is the exact sum of the widths of all its segments.
- Because every segment consumes its own contiguous bit slice, to **both bind and constrain** the same bit field, either nest a constraining inner pattern inside `(pattern : expr)` or attach an `if` guard to the arm—do **not** juxtapose a second literal segment of the same width alongside the binding segment.
- For the exact specification of bit numbering, width algebra, and memory byte-order mapping, see [BitVec Algebra and Program Synthesis](../../program-synthesis/bitvec-algebra.md).

### Base Type, Width Alignment, and Cross-Element Matching

Types participating in BitVector representation layouts declare their base element type via the official attribute `^attrs.layout.base_type(...)` (see [Attribute System](../../comptime/attribute.md) and [Official Attribute Keys Specification](../../comptime/official-attribute-keys.md)). The bit width of the declared base type serves as the alignment unit:

- Every BitVector pattern must align in total bit width with the applicable layout constraint.
- **Single-element mode (cross-element disabled):** The total bit width of the pattern must be **strictly equal** to the base type's width (or the matched `BitVec<W>` width `W`).
- **Cross-element mode (enabled via `^attrs.layout.dst`):** A single logical value (such as a variable-length UTF-8 code point or variable-width instruction encoding) may span multiple contiguous base elements. Each variant's total bit width must align with that logical multi-element layout (a positive multiple of the base type's width as declared by `^attrs.layout.dst`).

### Boundary with `BitVec` Operations

This chapter specifies **segmented bit matching**. Value-level `BitVec` operations—concatenation (`++`), bitwise `and` / `or` / `not`, slicing, slice write-back, type conversions, and lowering synthesis—are specified in [BitVec Algebra and Program Synthesis](../../program-synthesis/bitvec-algebra.md). Cross-element matching consumes the layout and multi-element reading contract provided by the declaring type.

---

### Radix Width Rules and Segment Width Calculation

Each literal segment's bit width is determined strictly by the pattern's leading radix prefix and the exact number of digits in that segment:

| Prefix | Radix | Bits per Digit | Valid Digits | Example Segment | Resulting Width |
|--------|-------|----------------|--------------|-----------------|-----------------|
| `0b` | Binary | `1` | `0`–`1` | `10110` | `5` bits |
| `0o` | Octal | `3` | `0`–`7` | `75` | `6` bits |
| `0x` | Hexadecimal | `4` | `0`–`9`, `a`–`f`, `A`–`F` | `A3` | `8` bits |

For non-literal segments:
- **`<expr>`:** Width is the compile-time bit width of the `BitVec` (or fixed-width) value produced by `expr`.
- **`(pattern : expr)`:** Width is the statically determined bit width of the type expression `expr` (for example, `u1` contributes `1` bit, `u8` contributes `8` bits, `BitVec<23>` contributes `23` bits).

#### Step-by-Step Layout Walkthrough

Consider an 8-bit packet header matched in binary:

```flurry
-- Bits numbered from MSB (left, bit 7) down to LSB (right, bit 0):
--   bits 7..5 : literal `101`        (3 bits)
--   bits 4..3 : (flags: BitVec<2>)   (2 bits)
--   bits 2..0 : (kind: BitVec<3>)    (3 bits)
--   Total     : 3 + 2 + 3 = 8 bits
fn decode_header(hdr: BitVec<8>) -> ?Tuple<BitVec<2>, BitVec<3>> {
    hdr match {
        0b101 (flags: BitVec<2>) (kind: BitVec<3>) => (flags, kind),
        _ => null,
    }
}
```

When `hdr` is `0b101_10_011`:
1. The high 3 bits (`101`) match the literal segment `101`.
2. The next 2 bits (`10`) are sliced out and bound to `flags: BitVec<2>`.
3. The lowest 3 bits (`011`) are sliced out and bound to `kind: BitVec<3>`.

If instead the scrutinee were `BitVec<16>`, the exact same 8-bit pattern would be **statically rejected** because total width `8 != 16`.

#### Explicit Rejection Cases

The following patterns are compile-time errors under Flurry's BitVector rules:

```flurry
-- Rejected 1: ordinary integer scrutinee without 'bitvec
fn bad_subject(raw: u8) -> bool {
    raw match {
        0b1010_0000 => true, -- static error: scrutinee must be BitVec, not u8
        _ => false,
    }
}

-- Rejected 2: total width mismatch (4 + 3 = 7 != 8)
fn bad_width(bits: BitVec<8>) -> bool {
    bits match {
        0b1010 (_: BitVec<3>) => true, -- static error: width 7 does not match BitVec<8>
        _ => false,
    }
}

-- Rejected 3: juxtaposed binding segment does NOT rename the prior literal segment
-- `0b1010 (hi: BitVec<4>)` consumes 4 + 4 = 8 bits total, not 4 bits!
fn wrong_aliasing(bits: BitVec<4>) -> BitVec<4> {
    bits match {
        0b1010 (hi: BitVec<4>) => hi, -- static error: total width is 8, not 4
        _ => 0,
    }
}

-- Valid way to both bind and constrain the same 4-bit slice:
fn bind_and_constrain(bits: BitVec<4>) -> ?BitVec<4> {
    bits match {
        0b(hi: BitVec<4>) if hi == 0b1010 => hi,
        _ => null,
    }
}

-- Rejected 4: non-const / runtime width in typed segment
-- fn dynamic_width(bits: BitVec<8>, n: usize) { ... 0b(_: BitVec<n>) ... }
-- static error: segment width must be statically determined
```

---

## Common Examples

### Negation, `or` Alternatives, and Candidate Bindings

BitVector patterns compose directly with pattern negation (`not`), alternative patterns (`or`), and exhaustiveness/coverage proofs:

```flurry
typealias Bits = BitVec<4>;
typealias Tail = BitVec<2>;

fn outside_prefix(value: Bits) -> bool {
    value match {
        not (0b10 (_: Tail)) => true,
        0b10 (_: Tail) => false,
    }
}

fn selected_segment(value: Bits) -> Tail {
    value match {
        0b (part: Tail) 11 or 0b00 (part: Tail) => part,
        _ => 0,
    }
}
```

How these two examples work:

- In `outside_prefix`, `not (0b10 (_: Tail))` excludes the four 4-bit values `0b1000` through `0b1011`; together, the two arms exhaustively cover all 16 possible values of `BitVec<4>`.
- In `selected_segment`, the first alternative extracts `part` from the high two bits when the low two bits are `11`, and the second alternative extracts `part` from the low two bits when the high two bits are `00`. Alternatives are tested in source order, selecting the **first** matching candidate.
- Segment checks observe candidate-local subjects internally and export **only explicitly declared bindings** (`part`); internal anonymous/temporary segment bindings need not coincide across alternatives.

#### Nesting, Precision, and Width Boundaries

- BitVector constraints may be embedded inside `struct` and `enum` patterns and still participate fully in negation (`not`) and exhaustiveness proofs.
- Computing a pattern complement (`not ...`) requires an **exact** bit-constraint region; an unknown guard provides only conservative positive coverage information and **cannot** be inverted into complement evidence.
- **Zero-width (`BitVec<0>`) and multi-word (`BitVec<128>`, `BitVec<256>`, etc.) bit vectors** always preserve their exact `BitVec` width and are never truncated to machine-word integers.
- `Copy` and drop checking on aggregate scrutinees remain independent of bit-level coverage analysis.

---

### Decoding IEEE 754 `f32` via `'bitvec`

```flurry
use std.prelude.*;

test {
    let num: f32 = 13.625;
    if num'bitvec matches 0b(sign: u1) (exponent: u8) (mantissa: BitVec<23>)
        if exponent == 130 and mantissa == 0b10110100000000000000000 {
        println("sign: {}, exponent: {}, mantissa: {}",
            sign'bitvec.as(u8), exponent, mantissa.as(u32));
    }

    num'bitvec match {
        0b(_: u1) 11111111 (mantissa: BitVec<23>)
            if mantissa != 0 => println("NaN"),
        0b(_: u1) 11111111 00000000000000000000000 => println("Infinity"),
        _ => println("finite"),
    }
}
```

Execution prints `sign: 0, exponent: 130, mantissa: 5898240`, followed by `finite`. Every pattern totals `1 + 8 + 23 = 32` bits:
- The first pattern binds all three fields (`sign`, `exponent`, `mantissa`) and checks their values in the guard.
- The classification `match` fixes the 8-bit exponent directly as the literal segment `11111111` rather than repeating an exponent binding segment.

---

### Cross-Element Layout: UTF-8 Code Points

Using `^attrs.layout.base_type(u8)`, `^attrs.layout.discrete_tag`, and `^attrs.layout.dst`, an `enum` can specify variable-length multi-byte encodings directly as BitVector patterns:

```flurry
use std.prelude.*;

^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
^attrs.layout.dst
enum Utf8CodePoint {
    one:   0b0(ascii_char: BitVec<7>),
    two:   0b110(ys: BitVec<5>) 10(zs: BitVec<6>),
    three: 0b1110(xs: BitVec<4>) 10(ys: BitVec<6>) 10(zs: BitVec<6>),
    four:  0b11110(ws: BitVec<3>) 10(xs: BitVec<6>) 10(ys: BitVec<6>) 10(zs: BitVec<6>),
}
```

Each variant aligns cleanly to a multiple of `u8` (8, 16, 24, and 32 bits respectively), allowing direct decoding without manual shifting or masking:

| Variant | Leading Tag Bits | Payload Segments | Total Width | Base `u8` Elements |
|---------|------------------|------------------|-------------|--------------------|
| `one` | `0` (1 bit) | `ascii_char: BitVec<7>` | 8 bits | 1 byte |
| `two` | `110` + `10` (5 bits) | `ys: BitVec<5>`, `zs: BitVec<6>` | 16 bits | 2 bytes |
| `three` | `1110` + `10` + `10` (8 bits) | `xs: BitVec<4>`, `ys: BitVec<6>`, `zs: BitVec<6>` | 24 bits | 3 bytes |
| `four` | `11110` + `10` + `10` + `10` (11 bits) | `ws: BitVec<3>`, `xs`/`ys`/`zs: BitVec<6>` | 32 bits | 4 bytes |

### Compile-Time Segment (`<expr>`) Example

When a fixed protocol prefix or magic nibble is shared across encoders and decoders, compute it once as a compile-time `BitVec` constant and splice it into patterns with `<expr>`:

```flurry
const MAGIC_PREFIX: BitVec<4> = 0b1010;

fn parse_tagged_nibble(byte: BitVec<8>) -> ?BitVec<4> {
    byte match {
        0b <MAGIC_PREFIX> (payload: BitVec<4>) => payload,
        _ => null,
    }
}
```

Because `MAGIC_PREFIX` has statically known width `4` and constant value `0b1010`, the pattern's total width is `4 + 4 = 8` bits, matching `BitVec<8>` cleanly and participating directly in exhaustiveness and synthesis.

---

## Key Differences from Rust, Zig, C, and C++

C, C++, Rust, and Zig do not provide a built-in pattern syntax combining radix prefixes (`0b`/`0o`/`0x`) with juxtaposed width-typed binding segments inside `match` / `is`:

| Ecosystem Approach | Comparison with Flurry |
|--------------------|------------------------|
| **C / C++:** Struct bitfields, or manual shifts and masks | Bitfields describe struct layout rather than `match`/`is` patterns; masking logic is scattered across expressions |
| **Rust:** Integer `match` arms, or external bitfield crates | Built-in `match` does not slice and bind arbitrary bit segments directly; bit extraction typically relies on shifts/masks or macros |
| **Zig:** `packed struct`, `@bitCast` | Extracts fields via type reinterpretation rather than radix-prefixed segmented patterns with exhaustiveness proofs |

Flurry expresses bit-level constraints directly in the **pattern language** (literal segments, `<expr>`, `(pattern : expr)`) and verifies width alignment against declared base-type and cross-element layout attributes.

---

## Local Computation in Guards and Coverage Analysis

Pattern guards on `BitVec` arms may compute locally using slice views, boolean match results, and mutable local bindings. Values previously saved into immutable bindings are unaffected when a mutable local variable is subsequently reassigned:

```flurry
fn selected(bits: BitVec<4>) -> bool {
    bits match {
        x if do {
            var part = x[0..2];
            let low = part;
            part = x[2..4];
            var accepted = (low matches 0b01) and (part matches 0b10);
            let saved = accepted;
            accepted = not accepted;
            saved and not accepted
        } => true,
        _ => false,
    }
}
```

In `selected`, the guard accepts **only** `0b1001`.

### What Coverage Analysis Tracks

1. **Slice positions and saved booleans:** Coverage analysis preserves exact bit-slice positions, saved boolean snapshots, and downstream branch ranges across negation and boolean equality comparisons, including for zero-width (`BitVec<0>`) and multi-word `BitVec` values.
2. **Chained boolean scrutinees:** Boolean results may themselves serve as pattern subjects—for example, `x and (x matches 0b01) is (selected if selected)` or `(x matches 0b01) match { true => true, false => false }`. Bindings introduced by such a pattern denote that boolean result, not a bit slice of the original vector. Matching and guards evaluate strictly in order; when a guard fails, subsequent arms receive the original scrutinee in a fresh candidate scope and never inherit bindings from the failed arm.
3. **Direct equality and inequality (`==`, `!=`):** Comparisons such as `x == 0b1001` or `x[0..2] == x[2..4]` contribute directly to coverage analysis:
   - Slice comparisons relate actual bit positions, so overlapping slices are never misidentified as independent values.
   - `x == x` holds uniformly for both zero-width and non-zero-width `BitVec` values.
   - Local constants explicitly typed as `BitVec` inside the guard block can be stored, reassigned, and compared.
4. **Known masks and bitwise `not`:**
   - `(x and 0b1100) == 0b1000` precisely accepts the four 4-bit values whose top two bits are `10`; `(x or 0b0011) == 0b1011` accepts the exact same set.
   - The analyzer tracks each bit's origin or constant value, so masked results can be sliced further, saved to locals, reassigned, or matched against bit patterns.
   - `x == not x` is proven statically **false** for every non-zero width, and statically **true** for zero width (`BitVec<0>`).
5. **Cross-bit combinations:** Relationships across distinct input bit ranges—such as `(x[0..2] and x[2..4]) == 0b01` or `(x[0..2] or x[2..4]) matches 0b10`—build precise per-bit true/false regions while retaining their linkage to the original input bits. Combined results may still be negated, recombined, sliced, and stored in local bindings.

### Soundness Boundaries and Non-Short-Circuiting

- **Budget and unknown-computation fallback:** Writes to outer variables or projected memory places fall outside local assignment analysis. External unknown arguments, opaque function calls, and overly complex bit relations that exceed the analysis budget revert conservatively to `Unknown` and cannot supply a coverage proof.
- **Strict evaluation of `BitVec` `and` / `or`:** Bitwise `and` and `or` on `BitVec` **always evaluate both operands**. Therefore, an expression such as `(unknown(x) and 0b0000) == 0b0000` **cannot** claim complete coverage merely because the masked output is constant—the region decomposition is purely a static analysis technique and neither introduces short-circuiting nor allows skipping unknown computations.

#### Guard Coverage Matrix Summary

| Guard Expression Shape | Static Coverage Evidence? | Notes |
|------------------------|---------------------------|-------|
| `x == 0b1001`, `x != 0b1001` | Yes (exact) | Tracks exact bit-value constraints |
| `x[0..2] == x[2..4]` | Yes (exact) | Preserves exact slice bit positions, including overlapping slices |
| `(x and 0b1100) == 0b1000` | Yes (exact) | Tracks per-bit origin and constant mask results |
| `(x or 0b0011) == 0b1011` | Yes (exact) | Equivalent region to masked `and` above |
| `x == not x` | Yes (exact) | Proven `false` for `W > 0`, proven `true` for `BitVec<0>` |
| `(x[0..2] and x[2..4]) == 0b01` | Yes (within budget) | Cross-bit boolean region decomposition; reverts to `Unknown` on budget exhaustion |
| Local `var` slice/bool reassignment inside `do { ... }` | Yes (exact) | Preserves saved immutable snapshots before reassignment |
| `(unknown(x) and 0b0000) == 0b0000` | **No (`Unknown`)** | `BitVec` `and` evaluates both operands; cannot skip `unknown(x)` |
| Writing outer `var` or projected field in guard | **No (`Unknown` / rejected)** | Outside local assignment analysis and observation boundaries |
| External opaque function call `check(x)` | **No (`Unknown`)** | Requires explicit fallback arm `_` |

---

## Runtime Implementation Guidance

1. **Inputs:** The `BitVec` scrutinee, the segmented pattern, and layout metadata (base width and cross-element flag) derived from attributes.
2. **Static preconditions:** Total pattern width must satisfy alignment constraints; every segment width must be statically determined; ordinary scrutinees must have type `BitVec` while enum representation patterns must satisfy their base-type contract. Code generation must not proceed if any precondition fails.
3. **Matching execution:** Slice segments sequentially from MSB to LSB. Literal and `<expr>` segments perform equality checks; `(pattern : expr)` segments pass the extracted slice to the inner pattern. Constructing a value of a typed segment (`expr`) must still uphold that type's representation and validity contract—matching bit width alone never bypasses valid-encoding checks.
4. **Cross-element execution:** Form the logical bitstream across the sequence of base elements before slicing, or emit an equivalent multi-element decision tree; observable semantics follow the logical bit layout.
5. **Compile-time rejections:** Width misalignment, non-`BitVec` ordinary scrutinees, and indeterminate segment widths are compile-time errors.

---

## Compiler Implementation Guidance

1. **Literal segment lexing:** Syntactically, literal segments parse as `id` or `integer`; semantic analysis inspects the source spelling and decodes fixed bit constraints according to the leading `0b`, `0o`, or `0x` radix.
2. **Parsing:** Match `0b` / `0o` / `0x` followed by `segment+`; delegate `<expr>` and `(pattern : expr)` to the standard expression and pattern parsers.
3. **Attribute reading:** Query `^attrs.layout.base_type(...)` and `^attrs.layout.dst` layout attributes; emit diagnostics for missing base types or width mismatches.
4. **Type and width checking:** Enforce `BitVec` scrutinees for ordinary value matching and base-type rules for enum representation patterns; verify that every `(pattern : expr)` target type has a statically known width; sum all segment widths and validate against the alignment rule.
5. **Lowering:** Emit decision trees, masks, and shift/compare sequences amenable to downstream superoptimization (see [Matching Automata and BitVector Synthesis](../../program-synthesis/matching-automata.md)); never elevate a specific optimization strategy into a language-level semantic requirement.
6. **Decoupling from enum/DST internals:** Cross-element matching consumes only two facts from the layout layer—**base width** and **cross-element enablement**—while the full layout attribute specification lives in the enum/layout chapters.
