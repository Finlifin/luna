# Fixed-Width `enum`: From Instruction Encoding to Discrimination

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/type/user-defined-types/fixed-width-enum-example.md)

## Introduction

A single fixed-width binary word can simultaneously carry **variant identity** (opcode and function bits) and **structured payload fields** (such as register indices), with zero extra discriminant tag bytes beside the encoding. This capability is essential in hardware instruction decoders, network packet headers, and wire formats where external specifications fix every bit position and appending a compiler tag would break binary compatibility.

This walkthrough uses the RISC-V `ADD` and `SUB` 32-bit R-type instructions to demonstrate how Flurry independently checks overall width, pairwise mutual exclusion, coverage (exhaustiveness), and named payload extraction—turning an external ISA encoding table directly into statically verified compiler obligations.

## Syntax

```text
enum_variant -> id: pattern
    | id { struct_field* }
attribute -> ^expr
```

These productions cover the representation-specific fragment used here; full `enum` syntax appears in [`enum`](enums.md). Bit-segment patterns follow [BitVector Patterns](../../control-flow/pattern-matching/bitvec.md). This example operates entirely within a single 32-bit instruction word and does not involve cross-element stream parsing.

## Formal Specification

### External Instruction Encoding (RISC-V R-Type)

Numbering bits from least-significant bit `0` to most-significant bit `31`, the RISC-V `ADD` and `SUB` encodings are:

| Bit Range | Width (bits) | `ADD` | `SUB` | Role |
|---|---:|---|---|---|
| `31..25` | 7 | `0000000` | `0100000` | `funct7` (distinguishes `ADD` vs. `SUB` at bit 30) |
| `24..20` | 5 | `rs2` | `rs2` | Second source register index |
| `19..15` | 5 | `rs1` | `rs1` | First source register index |
| `14..12` | 3 | `000` | `000` | `funct3` (fixed opcode sub-selector) |
| `11..7` | 5 | `rd` | `rd` | Destination register index |
| `6..0` | 7 | `0110011` | `0110011` | `opcode` (OP R-type) |

These encoding facts come directly from the [RISC-V Unprivileged ISA Specification (RV32/64G)](https://docs.riscv.org/reference/isa/unpriv/rv-32-64g.html). Total bit width is `7 + 5 + 5 + 3 + 5 + 7 = 32` bits. Note the scope boundary: this example encodes only the 32-bit instruction word layout—it does not embed memory endianness, instruction fetch alignment, or architectural register-file execution semantics into Flurry's type rules.

### Interpreting the Encoding in Flurry's Type System

1. **Overall width (`base_type(u32)`)**: With `^attrs.layout.base_type(u32)` and `^attrs.layout.discrete_tag`, the entire `enum` representation occupies exactly 32 bits. Fixed bit segments perform variant discrimination, while the three 5-bit slots (`rs2`, `rs1`, `rd`) serve as named payload fields. If `^attrs.layout.width(...)` is also supplied, it must agree with `u32` and cannot demand extra tag bits beyond `base_type`.
2. **Three-way pattern variant classification**: Fixed-width bit-pattern variants follow the unified three-way rule in [`enum` Pattern Representations](enums.md#pattern-representations):
   - A bit pattern whose bits are all fixed literals with no bindings (e.g., `zero: 0b0000_0000`) becomes a **unit variant**.
   - A bit pattern containing unconstrained/wildcard bits and no named bindings (e.g., `even: 0bxxxxxxx0`, `at: 0b0 (_: BitVec<7>)`) becomes a **single-position tuple variant** (payload type `base_type`, or `BitVec<W>` if `base_type` is omitted).
   - A bit pattern introducing named bitfields (such as `rs2`, `rs1`, `rd` below) or an outer `as` binding becomes a **struct variant** with fields matching the named bindings.
3. **Mutual exclusion vs. coverage**: `ADD` and `SUB` require opposite values at bit `30` (`0` vs. `1`), so the two variants are **mutually exclusive**. Mutual exclusion proves only that no 32-bit word matches both `ADD` and `SUB`—it does **not** claim that `{ADD, SUB}` covers all `2^32` values of `u32` or the entire RISC-V instruction set.
4. **Domain separation (`'bitvec` view vs. `enum` layout)**: Matching bit patterns against an ordinary runtime `u32` value still requires taking the explicit `'bitvec` view (`word'bitvec match { ... }`). Only `enum` representation patterns receive the `base_type` exemption. Sharing the same underlying bit-mask algebra never merges these two syntactic positions.

## Examples

### Declaring the 32-Bit `ArithmeticInstruction` `enum`

Translate the encoding table directly from MSB (`bit 31`) to LSB (`bit 0`):

```flurry
^attrs.layout.base_type(u32)
^attrs.layout.discrete_tag
enum ArithmeticInstruction {
    add: 0b0000000 (rs2: u5) (rs1: u5) 000 (rd: u5) 0110011,
    sub: 0b0100000 (rs2: u5) (rs1: u5) 000 (rd: u5) 0110011,
}

comptime {
    assumes Type.size_of(ArithmeticInstruction) == Type.size_of(u32);
}
```

Verification breakdown:

- **Bit-width sum**: `7 + 5 + 5 + 3 + 5 + 7 = 32` bits, matching `u32` exactly.
- **Zero tag overhead**: `assumes Type.size_of(ArithmeticInstruction) == Type.size_of(u32)` asserts statically that no extra discriminant storage is allocated.
- **Disjoint discrimination**: `add` fixes bit 30 to `0` while `sub` fixes bit 30 to `1`; all combinations of `rs2`, `rs1`, and `rd` remain completely orthogonal to variant discrimination.
- **Struct-variant construction**: Because `add` and `sub` declare named bitfield bindings, they are constructed and matched as struct variants (e.g., `ArithmeticInstruction.add { rd: 1, rs1: 2, rs2: 3 }`).

### Constructing, Matching, and Encoding `ArithmeticInstruction` Directly

Once a value has type `ArithmeticInstruction`, it is already guaranteed to be either a valid `add` or a valid `sub` encoding. Struct-variant construction packs the fixed opcode/function bits together with the three 5-bit register fields, and `match` extracts those fields without a fallback arm:

```flurry
fn encode_instruction(inst: ArithmeticInstruction) -> u32 {
    (inst'bitvec).as(u32)
}

fn format_checked(inst: ArithmeticInstruction) {
    inst match {
        .add { rd: rd, rs1: rs1, rs2: rs2 } => {
            println("ADD x{}, x{}, x{}", rd.as(u32), rs1.as(u32), rs2.as(u32));
        },
        .sub { rd: rd, rs1: rs1, rs2: rs2 } => {
            println("SUB x{}, x{}, x{}", rd.as(u32), rs1.as(u32), rs2.as(u32));
        },
    }
}

test {
    let add_word = encode_instruction(ArithmeticInstruction.add { rd: 1, rs1: 2, rs2: 3 });
    let sub_word = encode_instruction(ArithmeticInstruction.sub { rd: 1, rs1: 2, rs2: 3 });

    assumes add_word == 0x003100b3u32;
    assumes sub_word == 0x403100b3u32;

    let add_inst = ArithmeticInstruction.add { rd: 1, rs1: 2, rs2: 3 };
    let sub_inst = ArithmeticInstruction.sub { rd: 1, rs1: 2, rs2: 3 };
    format_checked(add_inst);
    format_checked(sub_inst);
}
```

Notice the exact binary breakdown of the two concrete instruction words used in both examples:

| Field (Bits) | `add { rd: 1, rs1: 2, rs2: 3 }` | `sub { rd: 1, rs1: 2, rs2: 3 }` |
|---|---|---|
| `funct7` (`31..25`) | `0000000` (`0x00 << 25`) | `0100000` (`0x20 << 25 = 0x40000000`) |
| `rs2` (`24..20`) | `00011` (`3 << 20 = 0x00300000`) | `00011` (`3 << 20 = 0x00300000`) |
| `rs1` (`19..15`) | `00010` (`2 << 15 = 0x00010000`) | `00010` (`2 << 15 = 0x00010000`) |
| `funct3` (`14..12`) | `000` (`0 << 12 = 0x00000000`) | `000` (`0 << 12 = 0x00000000`) |
| `rd` (`11..7`) | `00001` (`1 << 7 = 0x00000080`) | `00001` (`1 << 7 = 0x00000080`) |
| `opcode` (`6..0`) | `0110011` (`0x00000033`) | `0110011` (`0x00000033`) |
| **Combined 32-bit word** | **`0x003100b3`** | **`0x403100b3`** |

### Decoding Raw 32-Bit Words with Explicit `'bitvec`

Next, write a diagnostic decoder taking an arbitrary raw `u32`. Because the input domain is **all** `u32` values (not pre-validated `ArithmeticInstruction` values), the function takes `word'bitvec` explicitly and includes a wildcard fallback arm:

```flurry
fn describe_instruction(word: u32) {
    word'bitvec match {
        0b0000000 (rs2: u5) (rs1: u5) 000 (rd: u5) 0110011 => {
            println("ADD x{}, x{}, x{}",
                rd.as(u32), rs1.as(u32), rs2.as(u32));
        },
        0b0100000 (rs2: u5) (rs1: u5) 000 (rd: u5) 0110011 => {
            println("SUB x{}, x{}, x{}",
                rd.as(u32), rs1.as(u32), rs2.as(u32));
        },
        _ => println("not an ADD/SUB encoding"),
    }
}

test {
    describe_instruction(0x003100b3);
    describe_instruction(0x403100b3);
    describe_instruction(0x00000000);
}
```

Output:

```text
ADD x1, x2, x3
SUB x1, x2, x3
not an ADD/SUB encoding
```

Key observations:

- **Named operand reordering**: In the binary word, registers appear in the order `rs2` (bits 24..20), `rs1` (bits 19..15), `rd` (bits 11..7); in RISC-V assembly output, they print as `rd, rs1, rs2`. Named bindings make the reordering explicit and eliminate manual shift/mask offsets.
- **Two separate domains**: `0x00000000` is a concrete witness demonstrating that `{add, sub}` does not cover all `u32` words. `describe_instruction` inspects arbitrary `u32` words safely without performing an unchecked cast to `ArithmeticInstruction`.

### Static Rejection Boundaries (Counterexamples)

Small edits to the patterns immediately trigger exact compile-time diagnostics:

```flurry
-- Rejected (overlap): sub shares the exact fixed bits of add -> fails mutual exclusion
^attrs.layout.base_type(u32)
^attrs.layout.discrete_tag
enum OverlappingInstruction {
    add: 0b0000000 (rs2: u5) (rs1: u5) 000 (rd: u5) 0110011,
    sub: 0b0000000 (rs2: u5) (rs1: u5) 000 (rd: u5) 0110011,
}

-- Rejected (width mismatch): 7 + 6 + 5 + 3 + 5 + 7 = 33 bits != 32 bits of u32
^attrs.layout.base_type(u32)
^attrs.layout.discrete_tag
enum OverwideInstruction {
    add: 0b0000000 (rs2: u6) (rs1: u5) 000 (rd: u5) 0110011,
}
```

#### Guard Interaction Rule

If additional boolean guards were attached to pattern arms:

| Mask Relationship | User Guard Present? | Mutual Exclusion | Intersection |
|---|---|---|---|
| Disjoint (`((v1 XOR v2) AND (m1 AND m2)) != 0`) | No | Proven disjoint | Proven empty |
| Disjoint (`((v1 XOR v2) AND (m1 AND m2)) != 0`) | Yes | **Still proven disjoint** (guards only restrict matched values) | Proven empty |
| Compatible (`== 0`) | No | **Not disjoint** (overlapping bitstring witness) | Proven non-empty |
| Compatible (`== 0`) | Yes | **Residual (`Unknown`)** unless guards are proven contradictory | **Cannot** assume non-empty from mask alone |

### Comparing the Three Pattern Variant Shapes on Bit Patterns

The table below illustrates how small changes in bindings inside a 32-bit `base_type(u32)` `enum` select each branch of the three-way pattern variant rule:

| Variant Declaration | Value Set Size | Bindings Produced | Resulting Variant Kind | Construction Form |
|---|---:|---|---|---|
| `nop: 0b000000000000_00000_000_00000_0010011` | 1 (singleton) | None | Unit variant | `Inst.nop` |
| `raw_add: 0b0000000 (_: u5) (_: u5) 000 (_: u5) 0110011` | $2^{15}$ | None | Single-payload tuple variant (`u32`) | `Inst.raw_add(0x003100b3u32)` |
| `add: 0b0000000 (rs2: u5) (rs1: u5) 000 (rd: u5) 0110011` | $2^{15}$ | `rs2`, `rs1`, `rd` | Struct variant (`{ rs2: u5, rs1: u5, rd: u5 }`) | `Inst.add { rd: 1, rs1: 2, rs2: 3 }` |
| `tagged_add: (0b0000000 (_: u5) (_: u5) 000 (_: u5) 0110011) as word` | $2^{15}$ | `word` | Struct variant (`{ word: u32 }`) | `Inst.tagged_add { word: 0x003100b3u32 }` |

For whole-value-carrying variants (`raw_add` and `tagged_add`), construction validates the supplied `u32` against `(word AND M) == V_ADD` (compile error in comptime, runtime trap on mismatch); checked decoding from untrusted raw words uses `Inst.try_from(word) -> ?Inst`.

## Design Comparison with Other Systems Languages

- **C / C++**: Typically encodes instruction formats with manual shift/mask macros or C bitfields (whose bit ordering and packing are implementation-defined across ABIs).
- **Rust**: Uses integer bit shifts/masks or proc-macro crates over raw `u32` values rather than built-in bit-pattern enum variants.
- **Zig**: Uses `packed struct(u32)` and bit casts to inspect bit layouts.

Those techniques are effective low-level tools, but a raw bitfield struct layout is not equivalent to Flurry's combined static mutual-exclusion checking, pattern discrimination, and named payload extraction. For a detailed comparison of bit-pattern matching across languages, see [BitVector Patterns](../../control-flow/pattern-matching/bitvec.md).

## Runtime Implementation Guidance

- **End-to-end representation fidelity**: Layout attribute evaluation, variant construction, named-payload pattern matching, and read-only `'bitvec` views preserve the `base_type` and exact bit layout through FCU and IIR. Arbitrary 1–128-bit fixed-width integers (such as `u5`) work directly as register-slot payloads. An executable reference lives in [fixed-enum-encoding.fl](../../../development/examples/fixed-enum-encoding.fl).
- **Factored discrimination lowering**: Code generation may test the common fixed bits (`opcode` + `funct3` + shared `funct7` bits) once, then branch on bit `30` to distinguish `add` vs. `sub`, and finally shift/mask out only the register slots actually read by the arm body—avoiding redundant extraction of unused logical fields.
- **Invariant preservation across optimization**: Every lowered branch tree must accept the **exact same** set of `base_type` words before and after optimization.
- **Symmetric construction validation**: Construction writes the exact same fixed bits and payload bit slices used by discrimination, guaranteeing round-trip consistency (`match` always recognizes the constructed variant). For whole-value-carrying variants (binding-free multi-value tuple variants or outer-`as` struct variants), construction validates against the variant's fixed-bit mask or valid value range—rejecting invalid values at comptime and trapping at runtime on out-of-range inputs.

## Compiler Implementation Guidance

### Internal Bit-Mask Formulation

The fixed-bit constraints for `ArithmeticInstruction` compile internally to one shared mask `M` and two expected masked values `V_ADD` and `V_SUB`:

```text
Bit slices in M (1 = fixed bit, 0 = payload register slot):
  bits 31..25 (funct7): 1111111  -> 0xfe000000
  bits 24..20 (rs2):    00000    -> 0x00000000
  bits 19..15 (rs1):    00000    -> 0x00000000
  bits 14..12 (funct3): 111      -> 0x00007000
  bits 11..7  (rd):     00000    -> 0x00000000
  bits  6..0  (opcode): 1111111  -> 0x0000007f
  ---------------------------------------------
  M     = 0xfe00707f
  V_ADD = 0x00000033   (funct7=0000000, funct3=000, opcode=0110011)
  V_SUB = 0x40000033   (funct7=0100000, funct3=000, opcode=0110011)

matches_add(word) iff (word AND M) = V_ADD
matches_sub(word) iff (word AND M) = V_SUB
```

*(Internal mathematical notation; the three 5-bit register slots `rs2`, `rs1`, `rd` correspond to zero bits in `M`.)*

#### Bit-Slice Extraction and Packing Table

| Register Slot | Bit Slice `[lo..hi)` | Extraction Formula (`word'bitvec`) | Packing Contribution |
|---|---|---|---|
| `rs2: u5` | `[20..25)` | `((word >> 20) AND 0x1f)` | `(rs2.as(u32) << 20)` |
| `rs1: u5` | `[15..20)` | `((word >> 15) AND 0x1f)` | `(rs1.as(u32) << 15)` |
| `rd: u5` | `[7..12)` | `((word >> 7) AND 0x1f)` | `(rd.as(u32) << 7)` |

Because `rs2`, `rs1`, and `rd` are exact 5-bit unsigned integers (`u5`), their encoded values never overflow their 5-bit slots, so packing `V_ADD OR (rs2 << 20) OR (rs1 << 15) OR (rd << 7)` is guaranteed by construction to satisfy `(word AND M) == V_ADD`.

### Seven-Step Verification and Lowering Pipeline

1. **Confirm width and `base_type`**: Verify `base_type = u32` (32 bits) and check consistency with any explicit `width` attribute.
2. **Compile fixed-width patterns**: Lower each variant's bit pattern into `(mask, value)` constraints plus a payload-slot offset/width table (`rs2: [20..25)`, `rs1: [15..20)`, `rd: [7..12)`).
3. **Validate bit segments**: Confirm every segment has valid positive width, no gaps or overlaps inside the pattern, and total width equal to `32`.
4. **Prove pairwise mutual exclusion (`BV` fast path)**: Compute the common fixed-bit conflict directly without enumerating $2^{32}$ words:

```text
(V_ADD XOR V_SUB) AND (M AND M) = 0x40000000
```

Because `0x40000000 != 0` (bit 30 conflicts), `add` and `sub` are proven disjoint in $O(1)$ bit-word operations.

5. **Run coverage query separately**: Check whether any valid `u32` fails both masks; here `0x00000000` is an immediate non-coverage witness.
6. **Share one descriptor for construction and matching**: Drive both variant construction (`(rs2 << 20) | (rs1 << 15) | (rd << 7) | V_ADD`) and pattern matching from the single validated bit-layout table.
7. **Post-optimization equivalence check**: Verify that lowered discrimination trees preserve identical acceptance sets and extracted payload bits over all valid `base_type` encodings.

This example serves as a joint acceptance test for the `BV` fast path, `enum` total-width enforcement, construction/discrimination symmetry, and counterexample diagnostics. General guards or unknown widths continue to follow PTC's standard residual rules.

### End-to-End Verification Checklist

Any compiler or backend claiming conformance on fixed-width pattern enums should pass every check below on `ArithmeticInstruction` and its boundary mutations:

| Verification Item | Input / Mutation | Required Outcome |
|---|---|---|
| **Size parity** | `Type.size_of(ArithmeticInstruction)` | Equals `Type.size_of(u32)` (`4usize`), zero extra tag storage |
| **Mutual exclusion** | `add` vs. `sub` (`bit 30` differs) | Proven disjoint via `BV` mask fast path (`0x40000000 != 0`) |
| **Overlap rejection** | Change `sub` `funct7` from `0100000` to `0000000` | Static compile-time mutual-exclusion error |
| **Width rejection** | Change any `u5` register slot to `u6` | Static compile-time width error (`33 != 32`) |
| **Non-coverage witness** | Coverage query over `u32` | Reports `0x00000000` (or another unmatched word) as uncovered |
| **Round-trip construction** | `ArithmeticInstruction.add { rd: 1, rs1: 2, rs2: 3 }` | Encodes to `0x003100b3`, matches `.add` with `rd=1, rs1=2, rs2=3` |
| **Round-trip `sub`** | `ArithmeticInstruction.sub { rd: 1, rs1: 2, rs2: 3 }` | Encodes to `0x403100b3`, matches `.sub` with `rd=1, rs1=2, rs2=3` |
| **Raw `u32` domain check** | `describe_instruction(0x00000000)` | Requires explicit `'bitvec` view and falls into `_` arm cleanly |
| **Checked decoding** | `ArithmeticInstruction.try_from(raw)` | Returns present value for valid `add`/`sub`, `null` for `0x00000000` |
| **Factored lowering equivalence** | Check common `opcode`/`funct3` then `bit 30` | Identical acceptance set and extracted fields for all $2^{32}$ words |

#### Bit-Layout Diagram of `ArithmeticInstruction`

```text
 31      25 24   20 19   15 14  12 11    7 6       0
+----------+-------+-------+------+-------+---------+
|  funct7  |  rs2  |  rs1  |funct3|  rd   | opcode  |
+----------+-------+-------+------+-------+---------+
| 0000000  |  u5   |  u5   | 000  |  u5   | 0110011 |  ADD  (bit 30 = 0)
| 0100000  |  u5   |  u5   | 000  |  u5   | 0110011 |  SUB  (bit 30 = 1)
+----------+-------+-------+------+-------+---------+
```

Keeping the fixed-bit masks (`funct7`, `funct3`, `opcode`) and payload slices (`rs2`, `rs1`, `rd`) unified in one `enum` declaration ensures that hardware specification tables translate directly into verified compile-time constraints and zero-overhead machine code.
