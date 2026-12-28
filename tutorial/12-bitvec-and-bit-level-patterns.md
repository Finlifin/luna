# 12. BitVec and Bit-Level Pattern Matching

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/12-bitvec-and-bit-level-patterns.md)

Low-level formats—UTF-8 byte streams, network headers, floating-point encodings, and hardware instruction words—assign exact meaning to specific bit positions. Writing manual shift-and-mask expressions scatters magic offsets across code and makes width mismatches easy to miss.

Flurry treats exact-width bit sequences as first-class values (`BitVec<N>`) paired with MSB-to-LSB bit-pattern matching, algebraic slicing and concatenation, fixed-width pattern enums, and in-place bit-slice write-back.

## `BitVec<N>` and the `'bitvec` Take-View

`BitVec<N>` represents an exact sequence of `N` defined bits (`N >= 0`). It implements `Copy`, carries no signedness or numeric arithmetic of its own, and follows a single hardware-independent bit order across little-endian and big-endian targets:

- **Index `0` is the least-significant bit (LSB)**, and index `N - 1` is the most-significant bit (MSB).
- **Zero-width `BitVec<0>`** has one value (`0`), acts as the identity for concatenation (`empty ++ x == x`), and has no valid single-bit index.
- **Target-typed integer literals** check range statically (`0 <= val < 2^N`); writing `let b: BitVec<4> = 16;` is a compile-time error.

To view a numeric or layout-defined value as bits, apply the postfix `'bitvec` view:

```flurry
use std.prelude.*;

pure fn join_bytes(high: u8, low: u8) -> u16 {
    (high'bitvec ++ low'bitvec).as(u16)
}

pure fn swap_bytes(word: u16) -> u16 {
    let bits = word'bitvec;
    (bits[0usize..8usize] ++ bits[8usize..16usize]).as(u16)
}

test bitvec_snapshot_and_endian_independence {
    let joined = join_bytes(0xAFu8, 0x3Cu8);
    assert_eq(joined, 0xAF3Cu16);
    assert_eq(swap_bytes(0x1234u16), 0x3412u16);
}
```

Evaluating `word'bitvec` in a read position produces an **independent value snapshot**—mutating `word` afterward never changes `bits`. Every bit of a `BitVec<N>` must be defined, so taking `'bitvec` wholesale on a struct containing uninitialized padding bytes is rejected in `safe` code. Reading `char'bitvec` yields the 32-bit Unicode scalar value, while writing bits back into a `char` is disallowed so invalid surrogates cannot be forged.

## Concatenation, Slicing, Shifts, and Widening

`BitVec` provides a complete algebraic toolkit over bit positions:

| Operation | Operand Types | Result & Rule |
|---|---|---|
| `a ++ b` | `BitVec<M>`, `BitVec<N>` | `BitVec<M + N>`; `a` occupies high bits `N..(M + N)`, `b` occupies low bits `0..N` |
| `bits[i]` | `BitVec<N>`, `0 <= i < N` | `BitVec<1>` (single bit at index `i`) |
| `bits[lo..hi]` | `BitVec<N>`, `0 <= lo <= hi <= N` | `BitVec<hi - lo>`; `lo` and `hi` may be runtime if `hi - lo` is known at compile time |
| `a and b` / `a or b` | Equal-width `BitVec<N>` | Pointwise bitwise AND / OR; **always evaluates both operands** (never short-circuits) |
| `not a` | `BitVec<N>` | Flips only the `N` defined bits |
| `a << k` / `a >> k` | `BitVec<N>`, `k: u32` (`k < N`) | Logical zero-fill left / right shift |
| `a <<< k` / `a >>> k` | `BitVec<N>`, `k: u32` | Cyclic left / right rotation |
| `bits.as(uM)` | `BitVec<N>`, `M >= N` | Zero-extends at the MSB end to `uM` |

Direct narrowing via `.as(...)` is **always rejected** at compile time, even if the runtime value happens to fit. Slice out the exact bits you want first:

```flurry
use std.prelude.*;

pure fn low_byte(word: u16) -> u8 {
    -- Compile-time error: `word'bitvec.as(u8)` narrows 16 bits to 8 bits directly.
    word'bitvec[0usize..8usize].as(u8)
}

pure fn nibble_at(word: u16, start: usize) -> BitVec<4>
where requires start <= 12usize
{
    word'bitvec[start..(start + 4usize)]
}
```

When widening `BitVec<N>` to `uM` (`M >= N`), the verifier preserves the exact source range `0..=(2^N - 1)`. For instance, adding two `BitVec<4>.as(u8)` nibbles is statically known to be at most `30` and cannot overflow `u8`.

## MSB-to-LSB Bit-Pattern Matching

A BitVector pattern begins with a radix prefix (`0b`, `0o`, or `0x`) followed by juxtaposed segments ordered from **most-significant bit (left) to least-significant bit (right)**:

- **Literal segment** (`101`, `FF`): fixes exact bit values (`1` bit per binary digit, `3` per octal digit, `4` per hex digit).
- **Typed sub-pattern segment** (`(pat : Type)`): slices out a segment whose width is the static bit width of `Type` (such as `BitVec<4>`, `u8`, `u16`) and matches it against `pat`.
- **Compile-time constant segment** (`<expr>`): matches a compile-time `BitVec` constant of known width.

The sum of all segment widths must equal the scrutinee's `BitVec` width exactly. Ordinary integer scrutinees (like `u8`) require `'bitvec` explicitly:

```flurry
use std.prelude.*;

const MAGIC_PREFIX: BitVec<4> = 0b1010;

fn parse_frame_header(byte: u8) -> ?Tuple<BitVec<2>, BitVec<2>> {
    -- Total width: 4 (MAGIC_PREFIX) + 2 (flags) + 2 (kind) = 8 bits
    byte'bitvec match {
        0b <MAGIC_PREFIX> (flags: BitVec<2>) (kind: BitVec<2>) => (flags, kind),
        _ => null,
    }
}
```

Every segment consumes its own distinct bits. Writing `0b1010 (hi: BitVec<4>)` consumes `4 + 4 = 8` bits rather than aliasing the literal `1010`; to both bind and constrain the same slice, attach a guard such as `0b(hi: BitVec<4>) if hi == 0b1010`.

### Decoding UTF-8 with Bit Patterns

UTF-8 encodes Unicode scalar values across 1 to 4 bytes using leading bit prefixes (`0`, `110`, `1110`, `11110`) and continuation bytes (`10xxxxxx`). Combining `'bitvec` patterns with `++` turns the RFC 3629 bit table directly into readable, shift-free decoding code:

```flurry
use std.prelude.*;

fn decode_utf8_step(bytes: Slice<u8>) -> ?Tuple<u32, usize> {
    let b0? = bytes.get(0usize) else { return null; }

    b0'bitvec match {
        0b0 (ascii: BitVec<7>) => (ascii.as(u32), 1usize),
        0b110 (ys: BitVec<5>) => {
            let b1? = bytes.get(1usize) else { return null; }
            b1'bitvec match {
                0b10 (zs: BitVec<6>) => {
                    let cp = (ys ++ zs).as(u32);
                    return null while cp < 0x80u32; -- Reject overlong 2-byte sequence
                    (cp, 2usize)
                },
                _ => null,
            }
        },
        0b1110 (xs: BitVec<4>) => {
            let b1? = bytes.get(1usize) else { return null; }
            let b2? = bytes.get(2usize) else { return null; }
            (b1'bitvec ++ b2'bitvec) match {
                0b10 (ys: BitVec<6>) 10 (zs: BitVec<6>) => {
                    let cp = (xs ++ ys ++ zs).as(u32);
                    return null while cp < 0x800u32;
                    return null while cp >= 0xD800u32 and cp <= 0xDFFFu32; -- Reject surrogates
                    (cp, 3usize)
                },
                _ => null,
            }
        },
        0b11110 (ws: BitVec<3>) => {
            let b1? = bytes.get(1usize) else { return null; }
            let b2? = bytes.get(2usize) else { return null; }
            let b3? = bytes.get(3usize) else { return null; }
            (b1'bitvec ++ b2'bitvec ++ b3'bitvec) match {
                0b10 (xs: BitVec<6>) 10 (ys: BitVec<6>) 10 (zs: BitVec<6>) => {
                    let cp = (ws ++ xs ++ ys ++ zs).as(u32);
                    return null while cp < 0x10000u32 or cp > 0x10FFFFu32;
                    (cp, 4usize)
                },
                _ => null,
            }
        },
        _ => null,
    }
}
```

Notice how `(b1'bitvec ++ b2'bitvec)` joins continuation bytes into a single `BitVec<16>` matched in one `0b10 (ys: BitVec<6>) 10 (zs: BitVec<6>)` arm, and `(xs ++ ys ++ zs).as(u32)` reassembles the exact 16-bit code point without a single manual shift or mask.

## Fixed-Width Pattern Enums

With `^attrs.layout.base_type(...)` and `^attrs.layout.discrete_tag`, an `enum` can encode both its variant discriminant and its payload fields directly inside a fixed-width word with zero extra tag bytes:

```flurry
use std.prelude.*;

^attrs.layout.base_type(u32)
^attrs.layout.discrete_tag
enum AluInstruction {
    add: 0b0000000 (rs2: BitVec<5>) (rs1: BitVec<5>) 000 (rd: BitVec<5>) 0110011,
    sub: 0b0100000 (rs2: BitVec<5>) (rs1: BitVec<5>) 000 (rd: BitVec<5>) 0110011,
}

comptime {
    assumes Type.size_of(AluInstruction) == Type.size_of(u32);
}

fn format_alu(inst: AluInstruction) {
    inst match {
        .add { rd, rs1, rs2 } => {
            println("ADD x{}, x{}, x{}", rd.as(u32), rs1.as(u32), rs2.as(u32));
        },
        .sub { rd, rs1, rs2 } => {
            println("SUB x{}, x{}, x{}", rd.as(u32), rs1.as(u32), rs2.as(u32));
        },
    }
}
```

The compiler verifies statically that every variant sums to exactly `32` bits (`7 + 5 + 5 + 3 + 5 + 7 = 32`) and that `add` and `sub` are **mutually exclusive** (bit `30` is `0` vs. `1`). Because `add` and `sub` introduce named bitfield bindings, they construct and match as struct variants (`AluInstruction.add { rd: 1, rs1: 2, rs2: 3 }`). Adding `^attrs.layout.dst` extends this mechanism to variable-length multi-element layouts—the exact technique `std.text.utf8.Utf8CodePoint` uses in [`library/std/text/utf8.fl`](../library/std/text/utf8.fl).

## In-Place Bit-Slice Write-Back

Applying `'bitvec[lo..hi]` directly to a writable place updates only the selected bit range in place, without altering unselected bits:

```flurry
use std.prelude.*;

fn set_opcode(descriptor: *u32, opcode: u8)
where outcomes modify(descriptor)
{
    -- Updates bits 20..28 in place; bits 0..20 and 28..32 stay untouched.
    descriptor.*'bitvec[20usize..28usize] = opcode'bitvec;
}

test bitvec_writeback_and_overlap {
    var word: u16 = 0x1234u16;
    let snapshot = word'bitvec;

    -- Overlapping self-update snapshots the full RHS (`0x34`) before writing bits 4..12.
    word'bitvec[4usize..12usize] = word'bitvec[0usize..8usize];
    assert_eq(word, 0x1344u16);
    assert_eq(snapshot.as(u16), 0x1234u16);
}
```

Two important boundaries apply to bit-slice write-back:

1. **Snapshot isolation**: Assigning into an already-extracted local (`let b = word'bitvec;`) only modifies `b`, never `word`.
2. **Non-atomic / non-volatile**: Partial bit-slice write-back typically lowers to a read-modify-write over a wider machine word (`u16`, `u32`, `u64`). Two logically disjoint bit ranges (`0..4` and `4..8`) inside the same word cannot be written concurrently without synchronization, and hardware MMIO registers (`^attrs.mem.volatile`) require dedicated volatile access contracts.

## Summary

- `BitVec<N>` holds `N` defined bits indexed from LSB (`0`) to MSB (`N - 1`), independent of host endianness; `'bitvec` takes a value snapshot on read.
- Combine segments with `++`, extract fixed-width slices with `bits[lo..hi]`, widen with `.as(uM)` (slicing before narrowing), and remember that `BitVec` `and`/`or` evaluate both operands strictly.
- BitVector patterns (`0b`/`0o`/`0x`) match segments from MSB to LSB, checking total width statically and composing cleanly with guards, `or`, and `not`.
- Fixed-width discrete-tag enums (`^attrs.layout.base_type(...)` + `^attrs.layout.discrete_tag`) pack variant identity and bitfield payloads into a single machine word with static width and mutual-exclusion proofs.
- Writable place slices (`place'bitvec[lo..hi] = rhs`) update bits in place safely even across overlapping self-assignments, while remaining non-atomic and non-volatile.

---

**Previous:** [11. Runtime Purity Tiers and pure fn](11-runtime-purity-and-pure-functions.md) · **Index:** [Tutorial Home](README.md) · **Next:** [13. Unsafe Boundaries, Unions, and C FFI](13-unsafe-boundaries-unions-and-c-ffi.md)

**Authoritative References:**
- [BitVector Patterns](../docs/control-flow/pattern-matching/bitvec.md)
- [BitVec Algebra and Program Synthesis](../docs/program-synthesis/bitvec-algebra.md)
- [Fixed-Width `enum`: From Instruction Encoding to Discrimination](../docs/type/user-defined-types/fixed-width-enum-example.md)
- [`library/std/text/utf8.fl`](../library/std/text/utf8.fl)
