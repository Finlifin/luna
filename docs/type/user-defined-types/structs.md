# `struct`

**Languages:** English · [简体中文](../../../i18n/zh-CN/docs/type/user-defined-types/structs.md)

## Introduction

A `struct` aggregates a fixed set of named fields into a single composite nominal value. Two orthogonal ordering rules govern every `struct` in Flurry:

1. **Field names** determine which construction input binds to which field (construction arguments may be written in any order).
2. **Field declaration order** determines the exact evaluation order during construction, guaranteeing predictable side-effect sequencing.

Neither rule automatically dictates physical memory layout: unless explicitly constrained by a layout attribute (such as `^attrs.packed.byte` or `^attrs.packed.bit`), the compiler remains free to reorder physical fields and insert alignment padding for optimal cache locality and ABI efficiency.

Every `struct` declaration defines an **independent nominal type identity**—two distinct `struct` declarations never share the same type even if their field names and field types are identical.

## Syntax

```text
struct_def -> struct id clauses? { (configuration | struct_field | definition | statement)* }
struct_field -> id: expr (= expr)?
struct_construction -> expr { property* }
property -> id: expr
```

- Fields in a `struct` definition and `id: expr` properties in a construction expression are comma-separated.
- Definitions and statements ending with a closing brace `}` do not require a trailing semicolon.
- Prefix attributes (`^expr`) and generic `where` clauses follow the global grammar (`struct Pair where A, B { first: A, second: B }`).

## Formal Specification

### Construction Completeness and Initialization Order

Flurry enforces strict, unambiguous initialization rules on every `struct` construction:

1. **Fully named fields only**: Every construction property must be written explicitly as `field_name: expr`. Positional struct construction and field-name punning/shorthand (e.g., `Point { x, y }`) are not part of Flurry syntax.
2. **No unknown or duplicate fields**: Supplying a field name not declared on the `struct`, or supplying the same field name more than once, is a compile-time error.
3. **Unique initialization source per field**: Every declared field must resolve to exactly one source:
   - If the construction site provides an explicit `field: expr`, that expression is used;
   - Otherwise, if the `struct` declaration provides a default initializer (`field: T = default_expr`), that default expression is used;
   - If neither is present, construction is rejected statically. Flurry **never** implicitly zero-fills missing fields and **never** calls a `Default` trait behind the scenes.
4. **Declaration-order evaluation**: Initialization proceeds strictly in **field declaration order** (ignoring the syntactic order in which explicit properties appear at the construction site):
   - For each field in declaration order, select its active source (explicit input or declared default);
   - Evaluate that source expression and check/adapt it to the field's declared type;
   - When an explicit input overrides a declared default, the default expression is **not** evaluated at all.
5. **Fresh per-construction default evaluation**: A default expression is evaluated once for each construction that actually uses it—having a single textual definition inside `struct` never shares a runtime result across distinct instances. Pure compile-time caching still follows standard comptime execution rules.

### Physical Representation and Partial-Construction Safety

- **Decoupled layout**: For an ordinary `struct`, field declaration order governs initialization semantics, not physical byte offsets. Actual memory layout is determined by field types, target architecture, and explicit layout attributes. Structural field metadata (`meta`) and physical layout offsets (`Type.offset_of`) are separate, independently queryable layers.
- **No premature `self` access**: Resource cleanup on partial construction failure and access to in-progress fields are governed by Flurry's initialization and resource contracts; field default expressions do **not** gain implicit permission to reference a partially constructed `self`.

### Packed Layouts: `attrs.packed.byte` and `attrs.packed.bit`

When a program needs to disable compiler field reordering and alignment padding—for wire protocols, hardware registers, or tightly packed storage—it must opt in explicitly via the official prefix attributes in `attrs` (see [Official Attribute Keys](../../comptime/official-attribute-keys.md)). Bare internal keys and legacy in-body `.packed` configurations are forbidden:

- `^attrs.packed.byte` expands to `{ __flurry_packed_mode: .byte }`;
- `^attrs.packed.bit` expands to `{ __flurry_packed_mode: .bit }`.

Both attributes write to the single internal key `__flurry_packed_mode` (in the `Symbol` domain: `.byte` or `.bit`). Consequently, an outer prefix attribute overrides an inner setting for the same key, making the two modes mutually exclusive. `__flurry_packed_mode` is valid **only** on `struct` definitions.

#### 1. `attrs.packed.byte` (Byte-Level Packed Layout)

| Aspect | Normative Contract |
|---|---|
| **Physical layout** | Fields are laid out contiguously in **declaration order** with zero inter-field and zero trailing padding: `offset(f_0) = 0`, `offset(f_i) = sum_{j < i} size_of(f_j)`, total size `size = sum_i size_of(f_i)`, alignment `align = 1` |
| **Permitted field types** | Any valid runtime field type: scalars, pointers, function pointers, closures, `str`, `Symbol`, ordinary `struct`, nested `packed.byte` or `packed.bit` `struct`, `enum`, `Once`/`Drop` resources, and runtime-dependent types |
| **Pointer restrictions** | Taking an aligned field pointer `*FieldType` (such as `s.field.ref` or taking the address of `p.field`) is **forbidden**. Holding a pointer to the whole packed struct (`*S`) is allowed |
| **Field access & lowering** | Direct field reads and writes (`s.f`, `p.f`, `s.f = v`, `p.f.* = v`) execute as unaligned (`align 1`) accesses and lower to a packed aggregate (`LLVM <{ ... }>` with `align 1`) |
| **Width warning** | Not subject to the 256-bit width warning below |

#### 2. `attrs.packed.bit` (Bit-Level Packed Layout, Directly Lowered to `BitVec<W>`)

`attrs.packed.bit` packs fields contiguously at the **bit** level and translates directly to `BitVec<W>` in semantics and mid-end IR (see [BitVec Algebra and Program Synthesis](../../program-synthesis/bitvec-algebra.md)). This lets bit-packed structs reuse the complete `BitVec` slice/concatenation algebra and the `bitvec_opt` optimization and equivalence-verification pipeline without maintaining a second bitfield backend.

##### Bit Ordering and Offsets

Fields are packed **LSB-first (least-significant bit first)** in declaration order, matching `BitVec` bit indexing (where index `0` is the least-significant bit):

- `bit_offset(f_0) = 0`
- `bit_offset(f_i) = sum_{j < i} bit_width(f_j)`
- Logical total bit width: `W = sum_i bit_width(f_i)`
- Field `f_i` occupies the half-open bit slice `[bit_offset(f_i) .. bit_offset(f_i) + bit_width(f_i))`.
- In MSB-on-the-left `BitVec` concatenation and bit-pattern notation (`hi ++ lo`, `0b...`), earlier-declared fields appear at the lower (rightmost) bits:
  `s'bitvec == f_{k-1}'bitvec ++ ... ++ f_0'bitvec`.

##### Permitted vs. Rejected Field Types for `attrs.packed.bit`

`attrs.packed.bit` admits **exclusively** pure bit-representable POD types:

| Permitted Field Type | Exact Bit Width `bit_width` and Invariant |
|---|---|
| `bool` | **1 bit** (`false = 0b0`, `true = 0b1`) |
| Fixed-width integers | `u8`..`u128`, `i8`..`i128` (two's complement), `usize`/`isize` (target pointer bit width), and arbitrary fixed-width `uN`/`iN` (`N` bits) |
| `BitVec<N>` | `N` bits (including `N = 0`) |
| IEEE-754 floating-point | `f16` / `bf16` = 16 bits, `f32` = 32 bits, `f64` = 64 bits |
| `char` | 32-bit Unicode scalar value encoding (construction and writes must preserve Unicode scalar validity) |
| Fixed-width bit-encoded `enum` | Discrete-tag / bit-pattern `enum` with fixed bit width `width`, no non-bit-packed payload, and no `Drop` |
| `newtype` | Allowed **only** when its direct underlying representation is itself a permitted bit-representable type and it has no `Drop` (preserves bit width and invariants) |
| Nested `attrs.packed.bit` `struct` | Embedded directly at its exact logical width `W_inner` with **no** byte padding at the field boundary |
| `Void` or empty `attrs.packed.bit` `struct` | `0` bits (`W = 0`, equivalent to `BitVec<0>`, `size = 0`, `align = 1`) |

The following field types are **statically rejected** inside `attrs.packed.bit`:

- All pointer types (`*T`, function pointers, closures);
- `str`, `Symbol`, and comptime-only types (`Type`, `Integer`, etc.);
- Ordinary `struct`, `attrs.packed.byte` `struct`, general `Tuple`, and general `union`;
- Non-bit-encoded tagged-union `enum`;
- Qualified types: `?T`, `!E T`, `#E T`;
- Runtime-dependent types;
- Any type implementing `Drop` or carrying non-bit-POD resource contracts;
- Direct or indirect by-value recursive cycles.

##### Standalone Storage vs. Nested Bit Embedding

- When stored as a standalone value or as a field inside an ordinary or `attrs.packed.byte` struct, an `attrs.packed.bit` struct `S` has the exact target storage layout of `BitVec<W>`:
  `Type.size_of(S) == Type.size_of(BitVec<W>)` and `Type.align_of(S) == Type.align_of(BitVec<W>)`.
- Only when nested inside **another** `attrs.packed.bit` struct is `S` concatenated at its exact logical bit width `W` without padding up to a byte boundary.

##### Field Pointer Prohibition

Taking **any** pointer to any field of an `attrs.packed.bit` struct is strictly forbidden—even if that field happens to start on a byte-aligned bit offset. Holding a pointer to the whole struct (`*S`) is allowed.

##### Construction, Reads, Writes, and Shared `bitvec_opt` Pipeline

- **Construction**: Evaluate every field input/default strictly in **field declaration order**, then assemble the resulting bit segments via `BitConcat` in declaration bit order to produce `BitVec<W>`.
- **Field read**: Perform fixed-range extraction `bits[lo..hi]` on the underlying `BitVec<W>` and decode to the field type.
- **Field write and compound assignment**: Perform a non-atomic, non-volatile read-modify-write `bits[lo..hi] = encode(rhs)` on the underlying `BitVec<W>` (following the partial write-back semantics in [BitVec Algebra](../../program-synthesis/bitvec-algebra.md)).
- **Whole-value bit view and casts**:
  - `s'bitvec` yields the complete `BitVec<W>` with zero undefined padding bits.
  - `bits.as(S)` follows `BitVec` conversion rules: it is safe when all bit patterns are valid inhabitants of every field, and requires `unsafe` (with the caller discharging validity preconditions) whenever any field admits only a restricted domain (such as `char` or a sparse fixed-width `enum`).
- **Shared optimization pipeline**: Because construction, reads, writes, and views translate directly into `BitVec<W>` algebraic nodes (`Concat`, `Extract`, `Update`, `And`/`Or`/`Not`), `attrs.packed.bit` automatically inherits `bitvec_opt` algebraic rewrites, SAT equivalence proofs, CEGIS target instruction synthesis (e.g., synthesizing `bswap` for a 4-byte reversed bit-packed struct), and $O(\lceil W / W_{\text{target}} \rceil)$ baseline multi-word lowering.

##### Non-Fatal Width Warning (`W > 256`)

- Whenever any concrete `attrs.packed.bit` struct has logical total width `W > 256` bits (i.e., `W >= 257`), the compiler emits a **non-fatal warning** (`Level::Warning`, diagnostic `[W_PACKED_BIT_WIDTH]`) reporting the struct name, actual width `W`, and the 256-bit threshold, advising the author to consider `attrs.packed.byte` or splitting into smaller bit structures if strict bit-level packing is unnecessary.
- `W <= 256` emits no warning.
- `W > 256` never blocks compilation—lowering proceeds normally via baseline multi-word `BitVec<W>` operations.
- For generic `attrs.packed.bit` structs, the warning is checked per concrete monomorphized instance and deduplicated per instance.

#### 3. Current Implementation Status

- `library/attrs` provides `^attrs.packed.byte` and `^attrs.packed.bit` (producing `{ __flurry_packed_mode: .byte | .bit }`), and `library/meta` provides `Type.packed_mode() -> ?Symbol` and `Type.is_packed() -> bool`.
- **Byte-packed pipeline (`^attrs.packed.byte`)**: `fcu_elab`, `comptime_vm`, and `fcu_iir` (LLVM backend) consume `PackedMode::Byte` end to end—covering byte-packed layout calculation, rejecting aligned field pointer formation, and generating `LLVM <{ ... }>` (`align 1`) loads and stores.
- **Bit-packed pipeline (`^attrs.packed.bit`)**: `fcu_elab`, `fcu_verify`, `comptime_vm`, and `fcu_iir` (LLVM backend) consume `PackedMode::Bit` end to end—covering bit-representable POD/`Drop`/cycle/pointer checks, `[W_PACKED_BIT_WIDTH]` warnings above 256 bits (deduplicated per monomorphized instance), `s'bitvec` and safe/`unsafe` `bits.as(S)`, `BitVec<W>`/`iW` lowering, the shared `bitvec_opt` algebraic/CEGIS synthesis pipeline (such as synthesizing `bswap`), non-atomic static-mask RMW field write-back, and constant global evaluation.

## Examples

### Observable Declaration-Order Initialization and Per-Call Defaults

Using functions with visible output demonstrates that declaration order—not construction-site argument order—governs evaluation, and that overridden defaults never execute:

```flurry
fn supplied_width() -> u32 {
    println("width");
    640
}

fn default_height() -> u32 {
    println("default height");
    480
}

fn supplied_height() -> u32 {
    println("explicit height");
    720
}

struct Window {
    width: u32,
    height: u32 = default_height(),

    fn area(self) -> u32 {
        self.width * self.height
    }
}

test {
    let first = Window { width: supplied_width() }
    let second = Window {
        height: supplied_height(),
        width: supplied_width(),
    }
    let third = Window { width: 320 }

    println("areas: {}, {}, {}", first.area(), second.area(), third.area());
}
```

Output:

```text
width
default height
width
explicit height
default height
areas: 307200, 460800, 153600
```

Trace of all three constructions:

1. `first`: evaluates `supplied_width()` (`width`), then evaluates the default `default_height()` (`default height`).
2. `second`: although `height` is written before `width` in the literal, `width` is declared first—so `supplied_width()` runs before `supplied_height()`, and `default_height()` is skipped completely.
3. `third`: evaluates `default_height()` fresh again, confirming defaults are not evaluated once per type definition.

### Rejected Construction Cases

Each of the following constructions is a compile-time error:

```flurry
-- Rejected: required field `width` has neither an explicit input nor a default
let missing = Window {}

-- Rejected: field `width` is specified more than once
let duplicate = Window { width: 1, width: 2 }

-- Rejected: `depth` is not a declared field of Window
let unknown = Window { width: 1, depth: 2 }
```

### Packed Layouts in Practice (`attrs.packed.byte` and `attrs.packed.bit`)

Both byte-packed and bit-packed layouts are supported end to end through `PackedMode::{Byte, Bit}` and the `BitVec<W>` / `bitvec_opt` pipeline:

```flurry
^attrs.packed.byte
struct WireHeader {
    tag: u8,
    payload_len: u64,
}

^attrs.packed.bit
struct FlagsByte {
    ready: bool,         -- bit 0
    priority: u3,        -- bits 1..4
    channel: BitVec<4>,  -- bits 4..8
}
-- FlagsByte has total width W = 8, equivalent to BitVec<8>
-- (ready at bit 0, priority at bits 1..4, channel at bits 4..8).
-- Marking a POD struct with W > 256 bits as ^attrs.packed.bit emits [W_PACKED_BIT_WIDTH].

comptime {
    assumes Type.size_of(WireHeader) == 9usize;
    assumes Type.align_of(WireHeader) == 1usize;
    assumes Type.size_of(FlagsByte) == 1usize;
}
```

Rejected packed-struct examples:

```flurry
-- Rejected: cannot take an aligned field pointer from a packed.byte struct
fn bad_byte_field_ptr(h: WireHeader) -> *u64 {
    h.payload_len.ref
}

-- Rejected: pointers are forbidden as fields of attrs.packed.bit structs
^attrs.packed.bit
struct BadBitStruct {
    ptr: *u8,
}

-- Rejected: cannot take any field pointer from a packed.bit struct,
-- even if the field starts on a byte boundary
^attrs.packed.bit
struct AlignedBytes {
    lo: u8,
    hi: u8,
}

fn bad_bit_field_ptr(a: AlignedBytes) -> *u8 {
    a.lo.ref
}
```

### Worked `attrs.packed.bit` Bit Layout, Views, and Nesting

Trace the exact bit offsets, `BitVec` concatenation order, reads, and writes on `FlagsByte`:

| Field | Declaration Index | Bit Width | Bit Slice `[lo..hi)` | Position in `s'bitvec` (MSB-left) |
|---|---:|---:|---|---|
| `ready: bool` | 0 | 1 | `[0..1)` | Least-significant bit (`bit 0`) |
| `priority: u3` | 1 | 3 | `[1..4)` | Middle bits (`bits 3..1`) |
| `channel: BitVec<4>` | 2 | 4 | `[4..8)` | Most-significant nibble (`bits 7..4`) |

Because `s'bitvec == channel'bitvec ++ priority'bitvec ++ ready'bitvec`, constructing and mutating `FlagsByte` lowers directly to `BitVec<8>` algebra:

```flurry
test {
    var flags = FlagsByte {
        channel: 0b1010,
        priority: 0b101,
        ready: true,
    };

    -- LSB-first packing: channel=1010 (bits 7..4), priority=101 (bits 3..1), ready=1 (bit 0)
    -- Resulting BitVec<8>: 0b1010_1011 == 0xAB
    assumes (flags'bitvec).as(u8) == 0xABu8;

    -- Non-atomic RMW field update writes bits [1..4) without disturbing bits 0 or 4..8
    flags.priority = 0b010;
    assumes (flags'bitvec).as(u8) == 0xA5u8;

    -- Whole-value conversion from BitVec<8> is safe here because bool, u3, and BitVec<4>
    -- accept all bit patterns in their respective bit slices
    let rebuilt: FlagsByte = (0xA5u8'bitvec).as(FlagsByte);
    assumes rebuilt.ready and rebuilt.priority == 0b010;
}
```

#### Nesting Rules: `packed.bit` Inside `packed.bit` vs. Inside `packed.byte`

```flurry
^attrs.packed.bit
struct Nibble {
    a: bool,    -- bit 0
    b: u3,      -- bits 1..4  (logical width W = 4 bits; standalone storage = 1 byte)
}

^attrs.packed.bit
struct TwoNibblesBit {
    low: Nibble,   -- bits 0..4 (embedded at exact 4-bit logical width, no byte padding!)
    high: Nibble,  -- bits 4..8 (total W = 8 bits -> size_of = 1 byte)
}

^attrs.packed.byte
struct TwoNibblesByte {
    low: Nibble,   -- byte 0 (standalone BitVec<4> storage = 1 byte)
    high: Nibble,  -- byte 1 (total size_of = 2 bytes, align = 1)
}

comptime {
    assumes Type.size_of(Nibble) == 1usize;
    assumes Type.size_of(TwoNibblesBit) == 1usize;
    assumes Type.size_of(TwoNibblesByte) == 2usize;
}
```

| Container Kind | How `Nibble` (`W = 4`) Is Embedded | Total Size |
|---|---|---|
| Standalone `Nibble` | `BitVec<4>` target storage layout | 1 byte |
| Inside `attrs.packed.bit` (`TwoNibblesBit`) | Concatenated at exact logical width (`4 + 4 = 8` bits) | 1 byte |
| Inside `attrs.packed.byte` (`TwoNibblesByte`) | Contiguous byte-aligned storage (`1 + 1 = 2` bytes, `align = 1`) | 2 bytes |

### Generic `struct` with `where` Clause and Field Defaults

Generic structs declare parameters via `where` clauses (never angle brackets on the declaration header) and retain full declaration-order initialization:

```flurry
struct BoundedSlot where T, limit: u32 {
    value: T,
    retries: u32 = limit,
}

test {
    let slot = BoundedSlot<u64, 3> { value: 99u64 };
    assumes slot.value == 99u64 and slot.retries == 3u32;
}
```

### Partial-Construction Cleanup Order

When constructing a `struct` whose later field initializer can return early via an error (`!`) or optional (`?`), already-initialized earlier fields (in declaration order) are cleaned up in reverse initialization order according to Flurry's drop elaboration rules. Because initialization order is fixed by declaration order regardless of the syntactic property order at the construction site, partial-construction cleanup order is completely deterministic and independent of physical field layout.

### Comparison of the Three `struct` Layout Modes

| Layout Mode | Declaration Attribute | Field Order | Alignment | Field Pointer (`s.f.ref`) | Allowed Field Types | Width Warning |
|---|---|---|---|---|---|---|
| **Default** | None | Compiler-chosen | Natural max field alignment | Allowed | All runtime types | None |
| **Byte-packed** | `^attrs.packed.byte` | Declaration order, zero padding | `1` byte | **Forbidden** (whole `*S` allowed) | All runtime types (incl. `Drop`, pointers, closures) | None |
| **Bit-packed** | `^attrs.packed.bit` | Declaration order, **LSB-first** bits (`BitVec<W>`) | `align_of(BitVec<W>)` standalone; 0-pad when nested in `packed.bit` | **Forbidden** (whole `*S` allowed) | Bit-representable POD only (no pointers, `Drop`, `str`, `?T`, `!E T`) | Non-fatal `[W_PACKED_BIT_WIDTH]` when `W > 256` |

## Design Comparison with Other Systems Languages

- **Rust**: Supports field-init shorthand (`Point { x, y }`), tuple structs, and `#[repr(packed)]` (byte-level packing without bit-level `BitVec` lowering). See [Rust Struct Expressions](https://doc.rust-lang.org/reference/expressions/struct-expr.html).
- **C++**: Aggregate initialization imposes ordering constraints on designated initializers (which must follow declaration order). See [C++ Aggregate Initialization](https://eel.is/c++draft/dcl.init.aggr).
- **C**: Permits omitting fields in aggregate initializers with implicit zero-initialization; Flurry requires an explicit input or declared default for every field and never implicitly zero-fills.
- **Zig**: Supports declared default field values and `packed struct` with integer backing types.

Flurry requires full `field: expr` naming, evaluates in declaration order regardless of call-site property order, and cleanly separates byte-level packing (`attrs.packed.byte`) from bit-level `BitVec<W>`-backed packing (`attrs.packed.bit`).

## Runtime Implementation Guidance

- **Declaration-ordered initialization plan**: Lowering builds an initialization plan indexed by field declaration order rather than source property order. Each step records the field index, selected source expression, type adaptation/conversion, and initialized-field watermark so resource drop elaboration knows exactly which fields must be cleaned up if an earlier initializer fails or unwinds via an error return.
- **Side-effect preservation**: Physical field reordering is independent of the initialization plan. Optimizations must never reorder observable side effects across field initializers and must never speculatively evaluate an overridden default expression.

## Compiler Implementation Guidance

```text
plan_constructor(type, supplied):
    index := declared_fields_by_name(type)
    reject_unknown_and_duplicate_names(supplied, index)
    plan := []
    for field in declaration_order(type):
        source := explicit_input(field) or declared_default(field)
        if source absent: reject_missing_field(field)
        plan.append(check_and_adapt(source, field.type))
    return plan
```

*(In the pseudocode above, `or` selects the initialization source expression lazily—it does **not** evaluate both candidates.)*

Complexity and diagnostic invariants:

- Building the field-name index is $O(n)$ in the number of declared fields; matching $m$ supplied properties via hash lookup is amortized $O(n + m)$, excluding expression evaluation and type checking.
- Structural completeness checks (unknown and duplicate field names) must run immediately and never be skipped merely because a property's value expression has not yet been evaluated.
- When generic or staged deferral delays checking of a field expression, the concrete missing-field obligation is retained—a partially specified instance missing required fields must never be delivered.
