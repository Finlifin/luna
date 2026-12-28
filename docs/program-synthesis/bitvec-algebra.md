# BitVec Algebra and Program Synthesis

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/program-synthesis/bitvec-algebra.md)

## Overview

`BitVec<n>` represents an exact sequence of `n` defined bits. With `BitVec`, systems code can slice sub-ranges, concatenate bit segments, combine bit strings pointwise, and update bit fields in place without manually juggling integer masks, shift counts, sign-extension hazards, and width truncation at every expression site.

At the semantic level, `BitVec` operations specify **exactly how output bits are determined by input bits**. Flurry's compiler retains that algebraic bit-mapping structure into the intermediate representation:

1. It always constructs a **sound baseline lowering** directly from the algebraic specification.
2. Within bounded search budgets, it may search for target-specific instruction sequences—such as byte swaps, bit-field extracts, rotations, parallel bit deposits, or SIMD permutations—and substitute them **only** when formal equivalence and definedness proofs succeed.
3. Whether synthesis finds a faster candidate, exhausts its budget, or receives `Unknown` from a solver **never alters the observable behavior of the program**.

### Interaction with Sibling Specifications

`BitVec` algebra sits at the intersection of Flurry's type system, pattern matching, resource verification, and backend synthesis:

| Sibling Specification | Exact Interface Boundary |
|---|---|
| [Operators and Suffix Protocols](../basics/operators.md) | Defines precedence, whitespace separation, and trait dispatch for `++`, `<<`, `>>`, `<<<`, and `>>>`. |
| [BitVector Patterns](../control-flow/pattern-matching/bitvec.md) | Defines `0b` / `0o` / `0x` segmented bit-pattern destructuring and exhaustiveness rules. |
| [Type Reflection and Layout](../type/reflection-and-layout.md) | Governs exact bit representation widths, aggregate field offsets, and padding contracts. |
| [Contracts and Verification](../resource-management/contracts-and-verification.md) | Governs static and dynamic bounds proofs for `bits[i]`, `bits[lo..hi]`, and range-preserving widening. |
| [Moves and Initialization](../resource-management/moves-and-initialization.md) | Governs initialization checks, `Once` ownership, and `Drop` obligations across `'bitvec` reads and writes. |
| [IIR and Codegen](../compilation/iir-and-codegen.md) | Governs preserving high-level `BitVec` nodes in IIR before target lowering. |
| [Matching Automata and BitVector Synthesis](matching-automata.md) | Governs lifting byte/bit loops into block-scan automata, bounded lookbehind, and cross-block transfers. |

---

## Syntax

```text
bitvec_type       -> BitVec<expr>
take_view         -> expr'bitvec
bitvec_operation  -> expr ++ expr
                   | expr << expr
                   | expr >> expr
                   | expr <<< expr
                   | expr >>> expr
                   | expr and expr
                   | expr or expr
                   | not expr
                   | expr == expr
                   | expr != expr
index_application -> expr[expr]
range             -> expr .. expr
type_cast         -> expr.as(expr)
assignment        -> expr = expr
```

Every construct above reuses Flurry's [Global Grammar](../grammar/syntax):

- In `BitVec<n>`, `n` is a `comptime` integer width expression (`n >= 0`).
- Subscripting `bits[arg]` accepts either a single bit index `i` (producing `BitVec<1>`) or a half-open range `lo..hi` (producing `BitVec<hi - lo>`).
- Note that `++`, `<<`, `>>`, `<<<`, and `>>>` are whitespace-separated infix operators (`separated op`) routed through Flurry's suffix operator protocols (see [Operators and Suffix Protocols](../basics/operators.md)).
- Whether an expression appears in a value-read position or a writable place-update position—and which overload/protocol applies—is determined by type and elaboration context.

Segmented bit-pattern destructuring (`0b...`, `0o...`, `0x...`) is specified separately in [BitVector Patterns](../control-flow/pattern-matching/bitvec.md). This chapter introduces **no** dedicated keywords for `xor`, `shl`, `shr`, `rotl`, `rotr`, or `bitcast`.

---

## Formal Specification

### Values, Stages, and Deferred Width Computation

#### Value Model and `Copy` Semantics

A value of type `BitVec<n>` consists of `n` fully defined bits, where `n` is a non-negative integer (`n >= 0`):

- **Stage of width vs. contents:** During definition-site checking, `n` may remain a constrained compile-time parameter; when a concrete instance is delivered, `n` must resolve to a concrete non-negative integer. The bit contents themselves may originate either at `comptime` or at `runtime`.
- **No built-in signedness:** `BitVec<n>` carries no intrinsic signed or unsigned arithmetic interpretation. Numerical arithmetic and signed comparisons belong to numeric integer types.
- **First-class value with `Copy`:** `BitVec<n>` can be used as an ordinary parameter, return value, local variable, or aggregate field, and implements `Copy`. Copying a `BitVec<n>` duplicates only its `n` bit values—it never duplicates ownership of a source object, access capabilities, pointer provenance, or runtime-dependent environments.
- **Stage separation:** Knowing the algebraic structure of a `BitVec` expression at compile time does **not** mean knowing the runtime bit values it will receive. `BitVec` runtime values, compiler-internal bit-mapping graphs, and quoted CMTT code (`'(...)`) each obey their own stage contracts.

#### The Zero-Width Bit Vector (`BitVec<0>`)

`BitVec<0>` has exactly one inhabitant: the empty bit string (denoted by the integer literal `0` when typed as `BitVec<0>`).

| Property | Behavior on `BitVec<0>` |
|---|---|
| **Cardinality** | Exactly one value (`0`) |
| **Concatenation identity** | `empty ++ x == x` and `x ++ empty == x` for any `x: BitVec<n>` |
| **Bitwise complement** | `not empty == empty` |
| **Equality** | Any two `BitVec<0>` values compare equal (`==` yields `true`, `!=` yields `false`) |
| **Single-bit indexing** | No valid single-bit index exists (`empty[i]` is always out of bounds) |
| **Empty slicing** | `empty[0..0]` is valid and yields `empty`; any index `> 0` is invalid |

#### Deferred Width Formation (`defer BitVec<...>`)

Flurry allows signatures to compute `BitVec` widths in explicit deferred positions (`defer ...`) so that generic functions can be checked at their definition site and resolve their concrete `BitVec` width when instantiated with compile-time arguments at a call site:

```flurry
fn zeros() -> defer BitVec<N> where N: Integer { 0 }
fn sized(comptime width: Integer) -> defer BitVec<width> { 0 }
fn ones() -> defer BitVec<N> where N: Integer { not 0 }

fn example() -> bool {
    let empty = zeros<0>();
    let wide = sized(1024);
    empty == 0 and wide[0..512] == 0 and ones<8>() == 255
}
```

Key boundaries on deferred width formation:

1. **Rejected invalid widths:** Negative widths (such as `-1`), non-integer width expressions, and type mismatches discovered once concrete widths are formed are all statically rejected.
2. **Immediate vs. deferred type-formation sites:** Immediate type-formation positions—such as `impl` headers or `struct` field declarations—currently cannot retain an unresolved abstract deferred width and emit an explicit diagnostic. This implementation boundary does **not** narrow the language rule allowing constrained symbolic widths.
3. **Deferred built-in `not` on integer literals:** When a result type is still deferred, built-in `not` applied to integer literals (including chained negations such as `not not 0`) may wait for the concrete target context:
   - Definition-site checking still validates the literal token itself.
   - Concrete instantiation then checks the resolved target domain, literal range, and operation legality—for example, `not 256` inside an 8-bit `BitVec<8>` context remains a static error because `256` exceeds `0..=255`.
   - Writing `let x = not 0` without a target width context does **not** synthesize an arbitrary-width type.
   - This deferral path does **not** grant `Any`-typed variables bitwise operations, does **not** bypass floating-point operand checks or custom operator protocol checks, and does **not** imply that arbitrary generic bitwise operations are universally deferred.

#### Nested Deferred Widths in Function, Pointer, and Optional Types

Deferred `BitVec` widths may also appear nested inside function types, pointer types, or optional types. For example, forwarding a callback returning a caller-selected width:

```flurry
fn relay(
    comptime width: Integer,
    callback: defer (fn() -> BitVec<width>),
) -> defer (fn() -> BitVec<width>) {
    callback
}

fn callback_example() -> bool {
    let callback = relay(65, ones<65>);
    let nested = || callback();
    nested() == not 0
}
```

At the call site:

- `width` is resolved first (`65`), forming the concrete function type `fn() -> BitVec<65>`.
- A function returning `BitVec<64>` is rejected when passed to a `BitVec<65>` target.
- Nested optional types (`defer ?BitVec<width>`) still require a valid `Optional` constructor binding in scope, and nested pointer types (`defer *BitVec<width>`) preserve the exact concrete pointee type.

#### Function-Value Factories with Declared Type/Value Parameters

A factory may forward a clause-declared compile-time integer `N` whose concrete value is supplied at instantiation:

```flurry
fn factory() -> defer (fn() -> BitVec<N>) where N: Integer {
    ones<N>
}

fn factory_example() -> bool {
    let empty = factory<0>();
    let wide = factory<1024>();
    empty() == 0 and wide() == not 0
}
```

Rules governing deferred function-value factories:

- Definition-site checking validates the declaration, its clause domains (`N: Integer`), and the parameter protocol required of the returned function value, retaining the deferred signature description.
- Concrete instantiation substitutes `N` before forming the final executable function value and completing body checks.
- A deferred signature description is **not** itself an executable function type and cannot be used to bypass callable evidence checks.
- This path never erases `unsafe` qualifiers, program preconditions (`requires`), or unsupported optional / ordinary `comptime` parameter protocols attached to the function value.

#### Factories with Ordinary and Optional-Default `comptime` Parameters

A factory's width may equally come from an ordinary `comptime` parameter—including an optional parameter carrying a default value:

```flurry
fn ordinary_factory(comptime width: Integer)
    -> defer (fn() -> BitVec<width>) { ones<width> }

fn defaulted_factory(comptime .width: Integer = 8)
    -> defer (fn() -> BitVec<width>) { ones<width> }

fn ordinary_factory_example() -> bool {
    let wide = ordinary_factory(1024);
    let byte = defaulted_factory();
    let empty = defaulted_factory(.width = 0);
    wide() == not 0 and byte() == 255 and empty() == 0
}
```

Boundaries for ordinary/defaulted `comptime` factories:

- Definition-site checking preserves the ordinary `comptime` parameter slots; once the call supplies the actual argument, the deferred signature completes.
- Passing an explicit named override (`.width = 0`) skips evaluating the default expression; omitting the parameter evaluates the default and still reports any contract failure inside the default expression.
- A runtime boolean or runtime integer can **never** be promoted into a `comptime` width through this mechanism.
- The factory consumes its `comptime` inputs **before** returning an ordinary runtime callable (`fn() -> BitVec<8>`); this never implies that a returned runtime callable can erase unsatisfied `comptime` parameters of its own.

#### Deferred Width Formation Support Matrix

| Syntactic Position | Symbolic / Deferred `BitVec<N>` Allowed? | Checking Phase & Boundary |
|---|---|---|
| **Function return type (`-> defer BitVec<N>`)** | Yes | Signature checks domain `N: Integer`; concrete type formed on instantiation. |
| **Function parameter (`callback: defer (fn() -> BitVec<w>)`)** | Yes | Call site resolves `w` first, then validates concrete callback signature. |
| **Nested pointer / optional (`defer *BitVec<w>`, `defer ?BitVec<w>`)** | Yes | Preserves real pointee type and requires valid `Optional` constructor binding. |
| **Factory with `where N: Integer` or `comptime .width = 8`** | Yes | Preserves parameter slots, `unsafe`, and preconditions; consumes `comptime` args before returning callable. |
| **Deferred `not` on integer literal (`not 0`, `not not 0`)** | Yes (in deferred result context) | Literal syntax checked at definition; range checked against concrete `N` on instantiation. |
| **Unannotated local (`let x = not 0`)** | No | No target width exists; never synthesizes an arbitrary-width `BitVec`. |
| **Immediate `struct` field or `impl` header** | Not currently deferred | Emits explicit diagnostic; does not narrow the language rule permitting constrained widths. |

#### Rejected Deferred-Width Examples

```flurry
-- Rejected 1: Negative width is statically invalid upon instantiation
fn bad_negative_width() -> BitVec<0> {
    zeros<-1>()
}

-- Rejected 2: Literal 256 overflows 8-bit target even through deferred `not`
fn bad_deferred_not() -> BitVec<8> {
    not 256
}

-- Rejected 3: Concrete callback width mismatch (`BitVec<64>` != `BitVec<65>`)
fn bad_relay_width() -> BitVec<65> {
    let cb = relay(65, ones<64>);
    cb()
}

-- Rejected 4: Runtime integer cannot be promoted into a `comptime` width
fn bad_runtime_width(n: Integer) -> BitVec<8> {
    let _ = sized(n);
    0
}
```

---

### Width, Bit Ordering, and Memory Representation

Flurry defines a single, hardware-independent bit-order convention for all `BitVec` values:

1. **Index `0` is the least-significant bit (LSB).** Increasing indices move toward the most-significant bit (MSB), so bit `n - 1` is the MSB of `BitVec<n>`.
2. **Concatenation places the left operand above the right operand:** In `a ++ b` (where `a: BitVec<m>` and `b: BitVec<n>`), the bits of `a` occupy indices `n .. (m + n)` (high bits) and the bits of `b` occupy indices `0 .. n` (low bits).
3. **Bit-pattern literals read MSB-to-LSB:** Just like ordinary binary and hexadecimal numerals, `0b...` and `0x...` patterns place the most-significant digit on the left and the least-significant digit on the right.

For example, concatenating 8-bit `0xAF` with 8-bit `0x3C` yields 16-bit `0xAF3C`:

```text
Bit index:  15 14 13 12 11 10  9  8 |  7  6  5  4  3  2  1  0
Value:       1  0  1  0  1  1  1  1 |  0  0  1  1  1  1  0  0
Hex:        [    0xA   ][    0xF   ]|[    0x3   ][    0xC   ]
Source:     |<------ high (a) ----->|<------- low (b) ------>|
```

#### Independence from Host Endianness and Storage Padding

- **Endianness isolation:** Once bits have been read into a `BitVec`, all algebraic operations (`++`, slicing, `and`, `or`, `not`, shifts, rotations, equality) behave identically on little-endian and big-endian targets. Target byte order and memory layout apply **exclusively** when crossing the boundary between memory storage and `BitVec` values.
- **Exact value representation width vs. storage size:** The width of `x'bitvec` equals the **defined value bit representation width** of `x`'s type—not its padded byte allocation size. For example, a `u5` has a 5-bit representation (`BitVec<5>`), even if standalone storage rounds it up to a 1-byte slot.
- **Aggregate layouts:** Field bit offsets and padding inside `struct` or `enum` types are defined strictly by their representation/layout contract (see [Type Reflection and Layout](../type/reflection-and-layout.md)). Programmers must never guess aggregate bit layout from source field order or assume total byte size equals valid bit representation width.

#### Endianness Independence Walkthrough (`u16` Value `0x1234`)

Consider a `u16` holding the numeric value `0x1234`:

| Execution Stage | Little-Endian Target (`x86_64`, `aarch64`) | Big-Endian Target (`s390x`, `sparc64`) |
|---|---|---|
| **In-memory byte order `[addr+0, addr+1]`** | `[0x34, 0x12]` | `[0x12, 0x34]` |
| **Logical value `word'bitvec` (`BitVec<16>`)** | `0x1234` (bits `0..8` = `0x34`, bits `8..16` = `0x12`) | `0x1234` (bits `0..8` = `0x34`, bits `8..16` = `0x12`) |
| **Algebraic swap `(bits[0..8] ++ bits[8..16]).as(u16)`** | `0x3412` (`13330`) | `0x3412` (`13330`) |

Because `'bitvec` lifts a `u16` into its hardware-independent MSB-to-LSB value representation, `(bits[0..8] ++ bits[8..16]).as(u16)` always swaps the numeric low byte and high byte identically across every architecture.

---

### Literals and Algebraic Operations

#### Target-Typed Integer Literals

When an integer literal appears in a context expecting a concrete `BitVec<n>`:

- The literal must satisfy `0 ≤ value < 2ⁿ`.
- Any value outside `[0, 2ⁿ)` is a **static compile-time error**.
- Leading zeros or radix formatting (such as `0x00FF` or `0b00001111`) **never** override the target width `n` and **never** authorize silent truncation.
- When `n == 0`, the integer literal `0` denotes the unique empty `BitVec<0>` value; any positive literal (`1`, etc.) is rejected.

#### Complete Operator Reference

| Operation | Input Requirements | Result Type & Semantics |
|---|---|---|
| `a ++ b` | `a: BitVec<m>`, `b: BitVec<n>` (via `Add<.postfix = "+">`) | `BitVec<m + n>`, with `a` in bits `n..(m + n)` and `b` in bits `0..n` |
| `a << n`, `a >> n` | `a: BitVec<m>`, `n: u32` with precondition `n < m` (via `Lt`/`Gt` suffix protocols) | `BitVec<m>`, logical zero-fill shift left / right |
| `a <<< n`, `a >>> n` | `a: BitVec<m>`, `n: u32` (via `Lt`/`Gt` suffix protocols) | `BitVec<m>`, cyclic bit rotation left / right |
| `a and b`, `a or b` | `a: BitVec<n>`, `b: BitVec<n>` (strictly equal width `n`) | `BitVec<n>`, pointwise bitwise AND / OR across all `n` bits |
| `not a` | `a: BitVec<n>` | `BitVec<n>`, flips **only** the `n` defined bits (never leaks inverted padding bits) |
| `a == b`, `a != b` | `a: BitVec<n>`, `b: BitVec<n>` (strictly equal width `n`) | `bool`, exact bit-by-bit equality / inequality |
| `bits[i]` | `bits: BitVec<n>`, `0 <= i < n` | `BitVec<1>`, single bit at index `i` |
| `bits[lo..hi]` | `bits: BitVec<n>`, `0 <= lo <= hi <= n`, `hi - lo` statically known at `comptime` | `BitVec<hi - lo>`, contiguous sub-slice from bit `lo` (inclusive) to `hi` (exclusive) |

#### Strict Eager Evaluation of `and` and `or` on `BitVec`

Unlike boolean `and`/`or` (which short-circuit the right-hand operand), bitwise `and` and `or` on `BitVec<n>` follow ordinary binary operand evaluation:

- **Both operands are evaluated strictly once, left to right.**
- Even if the left operand is statically known to be `0` (for `and`) or all-ones `not 0` (for `or`), the compiler may replace the resulting *value* with the constant, **but must never eliminate observable side effects, panics, I/O, or resource movements inside the right operand**.

#### Dynamic Offsets vs. Static Slice Widths

In `bits[lo..hi]`, both `lo` and `hi` may be runtime expressions **as long as the difference `hi - lo` is statically determined at compile time**—for example, `bits[start..(start + 4usize)]` always has compile-time width `4`.

By contrast, extracting an arbitrary runtime-determined number of bits cannot produce a `BitVec<N>` whose compile-time width `N` is unknown; variable-length bit slices belong to a distinct runtime slice interface.

#### Bounds Checking and Endpoint Arithmetic

Range and index bounds follow Flurry's standard [Contracts and Verification](../resource-management/contracts-and-verification.md) discipline:

- Statically known out-of-bounds indices or inverted ranges (`lo > hi` or `hi > n`) are rejected at compile time.
- Dynamically computed indices require either a statically proved precondition (`assumes` / `requires`) or a checked runtime guard.
- Machine arithmetic computing `lo` or `hi` (such as `start + 4usize`) must satisfy its own non-overflow preconditions **before** bounds checking—an implementation may never allow `start + 4usize` to wrap around and then pass a bounds check accidentally.
- Empty slices (`lo == hi`, e.g., `bits[k..k]`) still require a valid endpoint `0 <= k <= n`.

#### Derived Operations and Protocol Boundary

- **Bitwise XOR** is directly expressible as `(a and (not b)) or ((not a) and b)` (and recognized by target synthesis as hardware `XOR` instructions).
- **Logical shifts (`<<`, `>>`) and cyclic rotations (`<<<`, `>>>`)** are provided via the `<` / `>` suffix operator protocols (see [Operators and Suffix Protocols](../basics/operators.md)); constant shifts and rotations can also be expressed directly through slicing and `++` concatenation.
- **Numeric arithmetic and signed comparisons** require converting to the appropriate integer type; the mere fact that an internal SMT bit-vector solver supports `bvadd` or `bvslt` never turns them into implicit source-level operations on `BitVec<n>`.

#### Constant Shift and Rotation Equivalence with Slicing and Concatenation

When a shift or rotation distance `k` is known at compile time on `x: BitVec<m>` (`m > 0`), the suffix protocol operations reduce directly to pure slicing and concatenation inside the synthesis DAG:

| Operation (`x: BitVec<m>`) | Precondition | Equivalent Slice/Concat Form (`BitVec<m>`) |
|---|---|---|
| `x << k` (logical left shift) | `0 <= k < m` | `x[0..(m - k)] ++ (0: BitVec<k>)` |
| `x >> k` (logical right shift) | `0 <= k < m` | `(0: BitVec<k>) ++ x[k..m]` |
| `x <<< k` (cyclic rotate left) | `r = k % m` | `x[0..(m - r)] ++ x[(m - r)..m]` |
| `x >>> k` (cyclic rotate right) | `r = k % m` | `x[0..r] ++ x[r..m]` |

Normalizing constant shifts and rotations into `Extract` + `Concat` allows the synthesizer to recognize that, for example, `(word << 8u32) or (word >> 8u32)` on `BitVec<16>`, `word <<< 8u32`, and `word[0..8] ++ word[8..16]` all represent the exact same bit permutation (`swap_bytes`). Conversely, dynamic runtime shift counts preserve `n < m` as an explicit domain precondition (`P(x, n)`) so candidate instructions never rely on undefined hardware shift-width behavior.

#### Operator Precedence Quick-Reference for `BitVec` Expressions

Following the precedence table in [Operators and Suffix Protocols](../basics/operators.md), mixed `BitVec` expressions parenthesize unambiguously:

| Expression | Canonical Parse Tree | Precedence Tiers Involved |
|---|---|---|
| `not a and b or c` | `((not a) and b) or c` | `90` (`not`) > `30` (`and`) > `20` (`or`) |
| `a == b ++ c` | `a == (b ++ c)` | `60` (`++`) > `40` (`==`) |
| `a ++ b << 1u32` | `(a ++ b) << 1u32` | `60` (`++`) > `55` (`<<`) |
| `a == b << 1u32` | `a == (b << 1u32)` | `55` (`<<`) > `40` (`==`) |
| `x'bitvec[0..8] ++ y'bitvec[0..8]` | `((x'bitvec)[0..8]) ++ ((y'bitvec)[0..8])` | `110` (`'`) > `100` (`[]`) > `60` (`++`) |

---

### Value Reads and In-Place Write-Backs

#### Snapshot Semantics of `'bitvec` Reads

Evaluating `value'bitvec` in a value-read context yields an independent `BitVec` snapshot of `value`'s bits at that program point:

- Subsequent writes to `value` never mutate a previously captured `let snapshot = value'bitvec;`.
- An optimizer may elide physically copying bits in registers or memory, provided this exact snapshot semantics remains indistinguishable to the program.

#### Reading `char` Bits and Scalar Validity Boundaries

Reading a `char` via `'bitvec` produces the 32-bit representation of its Unicode scalar value—for example, `'A''bitvec.as(u32)` evaluates to `65`.

However, reading an already-valid `char` does **not** imply that arbitrary 32-bit patterns represent valid `char` values:

- UTF-16 surrogate code points (`0xD800..=0xDFFF`) and values above `0x10FFFF` remain illegal `char` representations.
- The current implementation permits reading `char'bitvec`, while intentionally **not** yet supporting reconstructing `char` directly from `BitVec<32>` or mutating a `char` through bit write-back. Reading a `char`'s bits never provides a backdoor around Unicode scalar validity checks.

#### Writable Place Slices and Overlapping Self-Updates

When `'bitvec` is applied directly to a **writable place** and indexed by a bit or slice (`place'bitvec[lo..hi] = rhs`), the assignment updates the selected bit range in place:

1. **Width equality:** The right-hand side `rhs` must have exact width `hi - lo`. An integer literal on the right-hand side receives `hi - lo` as its target width.
2. **Non-aliasing of extracted values:** Once a `BitVec` value has been read into a variable (`let b = place'bitvec;`), assigning into `b` updates only `b`—it never writes back into `place`.
3. **Place, initialization, and invariant obligations:** Updating a place requires write permission to `place`, initialized state where preserved bits must be read, proper discharge of any overwritten resource obligations, and preservation of every representation invariant required by subsequent uses of `place`'s type.
4. **Overlapping self-assignment safety:** If the right-hand side reads from the same physical storage (such as `word'bitvec[4..12] = word'bitvec[0..8]`), the entire right-hand value is evaluated and snapshotted **before** any bit of the target range is overwritten—preventing partial-clobber corruption.
5. **Non-atomic / non-volatile storage footprint:** A partial bit-slice write-back is **neither `atomic` nor `volatile`**. Lowering typically executes a read-modify-write over a wider machine word (such as a `u16`, `u32`, or `u64`). Consequently, two bit ranges being logically disjoint (`[0..4]` and `[4..8]`) is **not** sufficient to make concurrent unsynchronized writes data-race-free.

#### Snapshot, Write-Back, Aliasing, and Concurrency Boundary Table

| Scenario | Normative Outcome | Rationale |
|---|---|---|
| `let s = w'bitvec; w'bitvec[0..8] = 0xAB;` | `s` retains pre-update bits; `w` updates in place. | `'bitvec` read produces an independent value snapshot, not a live view. |
| `w'bitvec[4..12] = w'bitvec[0..8];` | Complete RHS (`bits[0..8]`) captured before overwriting `bits[4..12]`. | Overlapping self-updates must never read partially clobbered storage. |
| Reading `padded_struct'bitvec` wholesale | Rejected in safe code (uninitialized padding bits). | Ordinary `BitVec` requires every bit to be defined; never silently zeroed. |
| Two threads unsynchronized on `w'bitvec[0..4]` and `w'bitvec[4..8]` | Data race (forbidden). | Physical read-modify-write covers a full storage unit wider than 4 bits. |
| Writing a bit field of a `^attrs.mem.volatile` MMIO register | Must use dedicated volatile/MMIO access contract. | Ordinary `'bitvec` slice write-back does not guarantee single-bus-width volatile semantics. |
| Reading `'A''bitvec` vs. writing `ch'bitvec[0..8] = 0xFF` | Reading `char` yields 32-bit scalar; bit write-back / reconstruction into `char` is unsupported. | Prevents bypassing Unicode scalar validity (surrogates and `> 0x10FFFF`). |

---

### Type Conversions (`.as(...)`)

| Target Type | Static Precondition | Conversion Semantics |
|---|---|---|
| `BitVec<m>` | `m >= n` | Zero-extends at the MSB end (`n..m` filled with `0`); original bits `0..n` preserved verbatim. |
| Unsigned integer `uM` | `M >= n` | Zero-extends at the MSB end to `M` bits and delivers the unsigned integer value. |
| Other type `T` | `n` equals `T`'s defined representation bit width | Pure bitwise reinterpretation according to `T`'s layout contract; performs **no** numeric rounding, sign conversion, or scaling. |

#### Strict Prohibition on Direct Narrowing

Converting a `BitVec<n>` directly to a narrower `BitVec<m>` (`m < n`) or narrower unsigned integer `uM` (`M < n`) via `.as(...)` is **always a static compile-time error**—even if the runtime or constant value happens to fit in the narrower width. Programmers must explicitly choose which bits to retain using a slice before converting (for example, `word'bitvec[0..8].as(u8)`).

#### Range Preservation During Program Verification

When an `N`-bit `BitVec<N>` is widened to an unsigned integer `uM` (`M >= N`), Flurry's range verifier preserves the exact tighter source-width bound:

- The resulting `uM` is known to lie strictly within `0..=(2^N - 1)` rather than widening conservatively to `0..=(2^M - 1)`.
- For `N == 0`, the resulting `uM` is proved identically `0`.
- Downstream arithmetic and bounds proofs may rely on this tighter range fact (for example, proving that `u3'bitvec.as(u8) + 1 <= 8` cannot overflow).
- Operand evaluation order remains unchanged. This rule grants **no** extra range guarantees for signed reinterpretations or arbitrary nominal types.

```flurry
-- Range verifier knows `lo: u8` lies strictly in `0..=15` (from `BitVec<4>`)
-- and `hi: u8` lies strictly in `0..=15`, so `lo + hi` is statically proved <= 30
-- and cannot overflow `u8` (`0..=255`).
pure fn sum_nibbles(byte: u8) -> u8 {
    let bits = byte'bitvec;
    let lo: u8 = bits[0..4].as(u8);
    let hi: u8 = bits[4..8].as(u8);
    lo + hi
}

-- Zero-width widening is statically proved identically `0u64`:
pure fn empty_to_zero(empty: BitVec<0>) -> u64 {
    empty.as(u64)
}
```

#### Safe vs. `unsafe` Reinterpretation Boundary

- **General reinterpretation (`bits.as(T)`) requires `unsafe`:** Matching bit width is only **one** prerequisite for constructing a valid `T`. Under `unsafe`, the caller remains responsible for upholding `T`'s valid bit encodings, structural invariants, runtime-dependent environments, and resource obligations.
- **Safe reinterpretation:** Permitted only when `T`'s own representation contract statically guarantees that **every** possible bit pattern of width `n` is a valid inhabitant of `T` and carries no extra construction or ownership invariants (such as plain unsigned integers `uM` with `M >= n`).

---

### Defined Bits, Padding, and Resource Obligations

Every bit of an ordinary `BitVec<n>` must be **defined**:

1. **No reading uninitialized padding:** Safe `'bitvec` reads require that every observed bit is initialized and legally accessible. An aggregate containing uninitialized padding bytes **cannot** be read wholesale as an ordinary `BitVec`; code must either read individual initialized fields or go through a low-level interface after satisfying an explicit full-initialization contract.
2. **No silent zeroing:** Taking `'bitvec` never silently zeroes padding bits, and entering an `unsafe` block never transforms an uninitialized or out-of-bounds read into defined bit values.
3. **No forging ownership or environments from bits:**
   - Two pointers sharing the same raw address bits does not prove the target memory is still live or validly accessible.
   - Observing the raw bit representation of an affine resource owner (`Once`) never authorizes reconstructing a second independent owner from those bits.
   - Types carrying runtime-dependent environments (such as allocator-parameterized containers) cannot conjure their required environment from raw bit strings.
   - All moves, initialization tracking, and `Drop` cleanups continue to obey [Moves and Initialization](../resource-management/moves-and-initialization.md).

---

### Program Synthesis and Safe Fallback

Flurry separates **semantic definition** from **instruction selection and superoptimization**:

- **Mandatory baseline lowering:** Every legal `BitVec` program has a deterministic, always-available baseline lowering derived directly from the algebraic operator definitions.
- **Proof-gated replacement:** The compiler may search for shorter or faster target instruction sequences and replace a pure bit-mapping region **only** when formal definedness and equivalence proofs succeed.
- **Unconditional fallback:** Whenever the search budget expires, the solver returns `Unknown`, or no candidate beats the baseline under the target cost model, the compiler keeps the existing verified baseline without error or warning.
- **Invariant under optimization flags:** Optimization levels (`-O0` vs. `-O2`) and target cost models may change *which* equivalent instruction sequence is emitted, **never** computed bit values, operand evaluation order, panic/bounds failure paths, or `Once`/`Drop` resource obligations.
- **Region scope:** Synthesis operates on extracted **finite acyclic bit-mapping regions**. This neither requires the user's whole program to be loop-free nor claims whole-program optimality. For how loops decompose into finite bit mappings, cross-block state transfers, and ordered actions, see [Matching Automata and BitVector Synthesis](matching-automata.md).

---

## Common Examples

### 1. Joining Bytes and Swapping Byte Positions

```flurry
use std.prelude.*;

pure fn join_bytes(high: u8, low: u8) -> u16 {
    (high'bitvec ++ low'bitvec).as(u16)
}

pure fn swap_bytes(word: u16) -> u16 {
    let bits = word'bitvec;
    (bits[0..8] ++ bits[8..16]).as(u16)
}

test {
    println("{}", join_bytes(0xAF, 0x3C));
    println("{}", swap_bytes(0x1234));
}
```

Output: `44860` (`0xAF3C`) and `13330` (`0x3412`). In `swap_bytes`, the original low byte (`bits[0..8]`) moves to the high half of the 16-bit result. Bit ordering is completely independent of host endianness; on targets with a byte-swap instruction (`bswap` / `rev16`), the synthesizer can recognize this bit permutation automatically.

### 2. Packing and Destructuring a 16-Bit Protocol Header

Here is a pedagogical 16-bit packet header layout: the top 3 bits store `kind`, the middle 5 bits store `flags`, and the bottom 8 bits store `length`:

```flurry
use std.prelude.*;

pure fn pack_header(kind: u3, flags: u5, length: u8) -> u16 {
    (kind'bitvec ++ flags'bitvec ++ length'bitvec).as(u16)
}

fn describe_header(word: u16) {
    word'bitvec match {
        0b(kind: u3) (flags: u5) (length: u8) => {
            println(
                "{} {} {}",
                kind'bitvec.as(u8),
                flags'bitvec.as(u8),
                length,
            );
        },
    }
}

test {
    let word = pack_header(5, 17, 42);
    println("{}", word);
    describe_header(word);
}
```

Output: `45354` and `5 17 42`. The three segments sum to `3 + 5 + 8 = 16` bits and appear in the exact same MSB-to-LSB order in both `pack_header` (`++`) and `describe_header` (`0b...`). Because the pattern imposes no extra fixed literal bits, this single arm exhaustively covers all `u16` encodings.

### 3. Composing Bitwise XOR from Base Algebra

```flurry
use std.prelude.*;

pure fn different_bits(left: BitVec<8>, right: BitVec<8>) -> BitVec<8> {
    (left and (not right)) or ((not left) and right)
}

test {
    println("{}", different_bits(0xAF, 0x3C).as(u8));
}
```

Output: `147` (`0x93`). `not` flips strictly the 8 valid bits of each operand. The compiler's synthesis pass can recognize this Boolean identity and lower it directly to a single hardware `xor` instruction without requiring target-specific code in the source.

### 4. Dynamic Start Offset with Fixed Compile-Time Result Width

```flurry
use std.prelude.*;

fn window(word: u16, start: usize) -> BitVec<4> {
    assumes start <= 12usize;
    word'bitvec[start..(start + 4usize)]
}

test {
    println("{}", window(0xABCD, 4usize).as(u8));
}
```

Output: `12` (`0xC`, bits `4..8` of `0xABCD`). The precondition `assumes start <= 12usize` executes before computing `start + 4usize` and slicing, simultaneously proving both that `start + 4usize` cannot overflow and that `start + 4usize <= 16`. Although `start` is runtime, the slice width `(start + 4usize) - start == 4` is statically fixed at compile time.

### 5. Place Write-Back, Snapshots, and Overlapping Self-Updates

```flurry
use std.prelude.*;

test {
    var word: u16 = 0x1234;
    let snapshot = word'bitvec;
    word'bitvec[0..8] = 0xAB;
    println("{} {}", word, snapshot.as(u16));
}
```

Output: `4779 4660` (`0x12AB` and `0x1234`). Mutating `word'bitvec[0..8]` updates `word` in place while `snapshot` retains its original value `0x1234`, demonstrating that a read `BitVec` is a value snapshot rather than a live storage alias.

Overlapping self-updates similarly snapshot the entire right-hand side before modifying the target bits:

```flurry
use std.prelude.*;

test {
    var word: u16 = 0x1234;
    word'bitvec[4..12] = word'bitvec[0..8];
    println("{}", word);
}
```

Output: `4932` (`0x1344`). The right-hand side captures `0x34` cleanly before bits `4..12` are overwritten.

### 6. Zero-Extended Widening and Explicit Narrowing via Slicing

```flurry
use std.prelude.*;

pure fn assemble_payload(high: BitVec<5>, low: BitVec<6>) -> u32 {
    (high ++ low).as(u32)
}

pure fn low_byte(word: u16) -> u8 {
    word'bitvec[0..8].as(u8)
}

test {
    println("{}", assemble_payload(0b10101, 0b101010));
    println("{}", low_byte(0x1234));
}
```

Output: `1386` (`0b10101_101010` zero-extended with 21 leading zeros into `u32`) and `52` (`0x34`). `low_byte` explicitly slices out the low 8 bits before `.as(u8)` instead of attempting an illegal narrowing cast.

### 7. Zero-Width `BitVec<0>` Identities

```flurry
use std.prelude.*;

test {
    let empty: BitVec<0> = 0;
    let bits: BitVec<8> = 0xAF;
    println("{} {}", (empty ++ bits) == bits, (bits ++ empty) == bits);
    println("{}", bits[8..8] == (not empty));
}
```

Output: `true true` and `true`. An empty result performs no bit-element loads, yet operand evaluation and dynamic slice endpoint checks (`0 <= 8 <= 8`) remain semantically preserved.

### 8. Side-Effecting Operands Are Preserved Even When Result Is Constant Zero

```flurry
use std.prelude.*;

fn produce_bits() -> BitVec<8> {
    println("produce");
    0xAF
}

test {
    let zero: BitVec<8> = 0;
    let result = zero and produce_bits();
    println("{}", result.as(u8));
}
```

Output: `produce` followed by `0`. Although `zero and _` is algebraically equal to `0`, `BitVec` `and` is non-short-circuiting, so `produce_bits()` must execute exactly once and print `produce`.

### 9. Matching Bit Width Does Not Guarantee Encoding Validity

```flurry
use std.prelude.*;

^attrs.layout.base_type(u8)
^attrs.layout.discrete_tag
enum ReadyFlag {
    idle: 0b00000000,
    ready: 0b00000001,
}

unsafe fn flag_from_bits(bits: BitVec<8>) -> ReadyFlag
where
    requires bits == 0 or bits == 1,
{
    bits.as(ReadyFlag)
}

test {
    unsafe {
        let flag = flag_from_bits(1);
        flag match {
            .idle => println("idle"),
            .ready => println("ready"),
        }
    }
}
```

Output: `ready`. `ReadyFlag` has only two valid 8-bit encodings (`0` and `1`). The 8-bit value `2` has the exact same width (`8`), yet violates `ReadyFlag`'s encoding invariant. The `unsafe` boundary assigns responsibility for the reinterpretation to the caller, and the `requires` contract states the exact precondition that must hold.

### 10. Shifts, Rotations, and `char` Bit Reads

```flurry
use std.prelude.*;

pure fn rotate_and_shift(x: BitVec<8>) -> BitVec<8> {
    let shifted = x << 2u32;
    let rotated = x >>> 3u32;
    shifted or rotated
}

test {
    let code_point: u32 = 'A''bitvec.as(u32);
    println("{} {}", code_point, rotate_and_shift(0b1001_0110).as(u8));
}
```

Here `'A''bitvec.as(u32)` evaluates to `65`, `x << 2u32` performs a logical left shift (valid since `2 < 8`), and `x >>> 3u32` performs a 3-bit cyclic right rotation over all 8 bits.

### 11. End-to-End 32-Bit Descriptor Assembly, Update, and Dynamic Windowing

The example below combines field packing (`++`), in-place slice updates (`place'bitvec[lo..hi] = ...`), value snapshots, dynamic window extraction with `assumes`, and segmented pattern decoding into one coherent systems workflow:

```flurry
use std.prelude.*;

-- 32-bit descriptor layout (MSB to LSB):
--   bits 31..28 : version  (4 bits)
--   bits 27..20 : opcode   (8 bits)
--   bits 19..4  : address  (16 bits)
--   bits  3..0  : flags    (4 bits)
pure fn make_descriptor(
    version: BitVec<4>,
    opcode: u8,
    address: u16,
    flags: BitVec<4>,
) -> u32 {
    (version ++ opcode'bitvec ++ address'bitvec ++ flags).as(u32)
}

fn update_opcode(desc: *u32, new_opcode: u8) {
    -- Updates bits 20..28 in place while preserving version, address, and flags
    desc.*'bitvec[20..28] = new_opcode'bitvec;
}

pure fn descriptor_nibble(desc: u32, nibble_index: usize) -> u8 {
    assumes nibble_index < 8usize;
    let start = nibble_index * 4usize;
    desc'bitvec[start..(start + 4usize)].as(u8)
}

fn inspect_descriptor(desc: u32) {
    desc'bitvec match {
        0b(ver: BitVec<4>) (op: u8) (addr: u16) (flags: BitVec<4>) => {
            println(
                "v={} op={} addr={} flags={}",
                ver.as(u8),
                op,
                addr,
                flags.as(u8),
            );
        },
    }
}

test {
    var desc = make_descriptor(0b0010, 0x3A, 0x1234, 0b1001);
    let before = desc'bitvec;
    update_opcode(desc.ref, 0x7F);
    inspect_descriptor(desc);
    println("old_op={} low_nibble={}", before[20..28].as(u8), descriptor_nibble(desc, 0usize));
}
```

Key properties demonstrated together:

- `make_descriptor` constructs the exact 32-bit word (`4 + 8 + 16 + 4 = 32`) with zero manual shifts or bitmasks.
- `before` captures an immutable snapshot before `update_opcode` mutates bits `20..28` through `desc.ref`.
- `descriptor_nibble` uses a runtime `nibble_index < 8usize` precondition so `start = nibble_index * 4usize` and `start + 4usize <= 32usize` are statically proved non-overflowing and in-bounds, while the slice width `4` remains a compile-time constant.
- `inspect_descriptor` destructures the exact same MSB-to-LSB layout exhaustively.

### 12. Rejected Compile-Time Examples

Each snippet below demonstrates a distinct static error and is intentionally invalid:

```flurry
-- Rejected 1: Integer literal 16 exceeds BitVec<4> range (0..=15)
test {
    let bits: BitVec<4> = 16;
}

-- Rejected 2: Bitwise `and` requires equal operand widths (4 != 8)
fn mismatched(left: BitVec<4>, right: BitVec<8>) -> BitVec<8> {
    left and right
}

-- Rejected 3: Direct narrowing from BitVec<16> to u8 is forbidden; slice first
fn narrow(bits: BitVec<16>) -> u8 {
    bits.as(u8)
}

-- Rejected 4: Zero-width BitVec<0> has no valid single-bit index
fn empty_index(bits: BitVec<0>) -> BitVec<1> {
    bits[0]
}

-- Rejected 5: Empty slice still requires endpoint within `0..=width` (17 > 16)
fn bad_empty_slice(bits: BitVec<16>) -> BitVec<0> {
    bits[17..17]
}

-- Rejected 6: Dynamic slice length cannot form a compile-time `BitVec<N>`
fn bad_dynamic_width(bits: BitVec<16>, len: usize) -> BitVec<8> {
    assumes len <= 16usize;
    -- Static error: `len - 0` is not statically determined at comptime
    bits[0usize..len]
}
```

Notice that an outer return type (`-> BitVec<8>` or `-> u8`) can never repair an invalid operand width, authorize silent bit truncation, or promote a runtime slice length into a compile-time `BitVec` width.

---

## Key Differences from Rust, Zig, C, and C++

| Language Approach | Comparison with Flurry |
|---|---|
| **C** | C has no built-in width-typed bit-segment concatenation or snapshot/write-back view; programs use unsigned integer masks, shifts, or implementation-defined bit-fields. Flurry preserves exact segment widths and algebraic bit mappings directly while keeping physical read-modify-write requirements explicit. |
| **Rust** | Rust provides integer bitwise operators (`&`, `\|`, `^`, `!`, `<<`, `>>`) distinct from short-circuit boolean `&&` / `\|\|`, alongside crate-level bit-field libraries. Flurry unifies bitwise `and` / `or` / `not` on `BitVec<n>` with eager dual-operand evaluation and algebraic slicing/concatenation. See [Rust Operator Expressions](https://doc.rust-lang.org/reference/expressions/operator-expr.html). |
| **Zig** | Zig provides arbitrary-bit-width integers (`u5`, `u23`), `packed struct`, and `@bitCast`. Flurry's `BitVec` algebra additionally models arbitrary slicing, concatenation, in-place slice updates, and zero-extending widening under one unified value-and-synthesis algebra. See [Zig `@bitCast`](https://ziglang.org/documentation/master/#bitCast). |
| **C++** | C++ splits bit manipulation across integer operators, `std::bitset`, and `std::bit_cast`. `std::bit_cast` enforces strict equal-size and trivially-copyable requirements and is distinct from Flurry's zero-extending widening or `unsafe` reinterpretation of general types. See [C++ `std::bit_cast`](https://eel.is/c++draft/bit.cast). |

All of these languages can also optimize bit manipulation into efficient machine instructions; Flurry's `BitVec` specification does not rest on claiming other languages cannot produce the same machine code.

---

## Runtime Implementation Design Guidance

### Baseline Representation and Operations

A baseline runtime implementation selects a machine word or fixed array of machine words large enough to store `N` bits while tracking the number of active tail bits in the final word. Materialized ABI layout is target-defined; abstract intermediate expressions do not require stack/memory materialization when held in registers.

Baseline lowering follows five steps:

1. **Boundary load:** At the `'bitvec` read boundary, extract source bits according to the target's layout and endianness after satisfying access and initialization preconditions.
2. **Concatenation (`a ++ b`):** Place `b` at bit offset `0` and `a` immediately above it at bit offset `width(b)`, assembling across machine-word boundaries when `width(a) + width(b)` spans multiple words.
3. **Pointwise ops (`and`, `or`, `not`):** Operate strictly over the `N` valid bits; after `not`, mask off unused high-end padding bits in the trailing word so stale bits never pollute subsequent comparisons or conversions.
4. **Slicing (`bits[lo..hi]`):** Verify endpoint bounds first, then shift/extract from offset `lo`. For zero-width slices (`hi == lo`), directly produce the empty `BitVec<0>` value without dereferencing a first word.
5. **Conversions (`.as(...)`):** Zero-extend high bits when widening; when reinterpreting to another type `T`, honor `T`'s concrete layout, runtime environment, and resource delivery obligations.

**Host-UB avoidance:** Code generators must never emit undefined shift counts equal to or greater than machine word width `W` (for instance, `1u64 << 64`). Handle zero-width values, word-aligned concatenations, intra-word extractions, and cross-word extractions on distinct clean code paths, allowing target optimization to simplify constant cases safely.

On a target with machine word width `W`, materialized storage and baseline word-wise operations take `O(⌈N / W⌉)` time and space; small fixed widths lower to a handful of straight-line instructions—completely independent of whether the synthesizer discovers a better sequence.

#### Multi-Word Layout and Edge-Case Lowering Table (`W = 64`)

| Type | Active Words | Trailing Mask (Applied After `not`) | Key Boundary Hazards Prevented |
|---|---|---|---|
| `BitVec<0>` | `0` (ZST) | N/A | Never dereferences word `0`; `empty ++ x` folds directly to `x`. |
| `BitVec<5>` | `1` (`u64`) | `0x1F` (`(1 << 5) - 1`) | High 59 padding bits always cleared after `not` so `==` and `.as(u64)` stay exact. |
| `BitVec<64>` | `1` (`u64`) | `0xFFFF_FFFF_FFFF_FFFF` | Avoids UB `1u64 << 64` when computing mask; exact single-word register path. |
| `BitVec<65>` | `2` (`Array<u64, 2>`) | Word 0 full, Word 1 masked by `0x1` | Cross-word extraction splits `[lo, 64)` and `[64, hi)` without shift-by-64 UB. |
| `BitVec<1024>` | `16` (`Array<u64, 16>`) | All 16 words full | Word-aligned slices copy whole words directly without cross-word bit shifting. |

#### Concrete Cross-Word Extraction Trace (`BitVec<128>` Slice `[60..68]`)

When slicing 8 bits `[60..68)` out of a `BitVec<128>` stored as two 64-bit words `(word0, word1)`:

```text
lo = 60, hi = 68, width = 8 (W = 64)
low_part_width  = 64 - 60 = 4   (bits 60..64 live in top 4 bits of word0)
high_part_width = 68 - 64 = 4   (bits 64..68 live in bottom 4 bits of word1)

1. low_bits  = word0 >> 60                    -- shift count 60 < 64 (valid)
2. high_bits = (word1 & 0xF) << 4             -- shift count 4 < 64 (valid)
3. result    = low_bits | high_bits           -- exact 8-bit result, high 56 bits = 0
```

Every shift count is strictly in `0..64`, and when `lo % 64 == 0` (word-aligned slice), the implementation branches directly to the single-word path so `64 - (lo % 64)` never evaluates to a 64-bit shift.

### In-Place Slice Write-Back Plan

```text
Input:   writable place p, half-open bit range [lo, hi), evaluated RHS value r
Requires: width(r) == hi - lo; 0 <= lo <= hi <= bit_width(p);
          write access and overwritten resource obligations discharged

1. Snapshot and retain `r` so it no longer depends on storage about to be overwritten.
2. Identify the covered machine storage unit(s) and preserved complement bits,
   establishing the exact physical read/write footprint.
3. Execute a valid read-modify-write plan replacing bits [lo, hi) with `r`
   while preserving all bits outside [lo, hi).
4. Re-establish representation and state invariants required for subsequent uses of `p`.
5. Commit the updated storage state, invalidating memory facts tied to the previous bits.
```

Crucial safety rules for write-back:

- If a read-modify-write plan would read **uninitialized preserved bits**, that plan is invalid; the lowering must either use a proven full-unit write strategy or diagnose missing initialization evidence.
- `atomic`, `volatile`, and hardware MMIO accesses require dedicated synchronization/access contracts and may **never** silently reuse ordinary read-modify-write sequences.
- At runtime, compiled programs execute only the emitted instructions and required checks—the synthesis search engine is **never** invoked during runtime execution.

#### Concrete Single-Word Write-Back Lowering Trace

Consider the overlapping self-update `word'bitvec[4..12] = word'bitvec[0..8];` on `var word: u16 = 0x1234`:

```text
1. Snapshot RHS:      rhs_bits   = (word >> 0) & 0x00FF   -- 0x0034 (8 bits)
2. Clear target hole: preserved  = word & 0xF00F          -- 0x1004 (bits 12..16 and 0..4)
3. Shift RHS to slot: positioned = (rhs_bits << 4)        -- 0x0340 (bits 4..12)
4. Merge and commit:  word       = preserved | positioned -- 0x1344 (4932)
```

Because step 1 snapshots `rhs_bits` completely before step 4 mutates `word`, overlapping ranges (`[0..8]` and `[4..12]`) always produce the exact algebraic result `0x1344`, never observing a partially written word. For multi-word targets where `[lo, hi)` crosses a word boundary at bit `W`, the exact same 4-step pattern splits cleanly into a low-word RMW on `[lo, W)` and a high-word RMW on `[0, hi - W)` after snapshotting the entire `rhs_bits` first.

---

## Compiler Implementation Guidance

### Separating Value Reads from Place Updates Across Phases

- **AST lowering to HIR:** Lower `'bitvec` directly into a dedicated `BitVecView` HIR node preserving both its operand expression and exact source span.
- **Elaboration:** Distinguish value-read contexts from writable place-update contexts. Two expressions sharing the exact same `BitVec<n>` type do **not** share storage provenance.
- **Type checking vs. program verification:** Width constraints, slice result widths (`hi - lo`), and static conversion legality belong to type checking. Concrete read/write permissions, dynamic bounds proofs, initialization state, resource discharge, and post-write validity belong to program verification. Note that `hi - lo` being statically known at compile time does **not** require `hi` and `lo` individually to be compile-time constants.
- **Normalization, instantiation, and IIR:** Normalization establishes checking obligations; instantiation resolves all `comptime` widths to concrete integers. IIR may retain high-level `BitVec` concatenation, extraction, and write-back nodes without prematurely lowering to SSA masks and shifts (see [IIR and Codegen](../compilation/iir-and-codegen.md)).

### Extracting Pure Finite Bit-Mapping Regions

The following internal representation illustrates how the synthesizer isolates pure bit mappings (internal compiler notation, not standard library types):

```text
Node = Input(width, identity)
     | Constant(width, bits)
     | Concat(left, right)
     | Extract(input, start, width)
     | And(left, right) | Or(left, right) | Not(input)
     | Equal(left, right)
     | ZeroExtend(input, width)

Region = input_values + domain_precondition + output_nodes + behavior_boundary
```

Region extraction invariants:

1. **Strict boundary separation:** Before entering the pure mapping core, all operand reads, function calls, and bounds checks already have fixed semantic positions; observable behaviors remain anchored to `behavior_boundary`. In-place write-back connects the computed output to the place contract and is never treated as a freely reorderable pure node.
2. **Version-aware sharing:** Structurally identical pure nodes may be hash-consed/shared, **except** inputs coming from distinct memory versions may never be merged merely because they share the same syntactic expression.
3. **No forced inlining:** Expanding loops or crossing function boundaries to enlarge a synthesis region requires explicit unrolling and purity evidence; finite-mapping synthesis never forces ordinary calls to inline unconditionally.

### Baseline Lowering, Bounded Search, and Formal Verification

```text
reference = lower_baseline(region)
best = reference
while search_budget_remaining():
    candidate = propose_candidate(region, target_isa, verified_algebra)
    if not satisfies_static_width_and_target_constraints(candidate):
        continue
    proof = verify_definedness_and_equivalence(region.domain, candidate, reference)
    if proof is Valid and cost(candidate) < cost(best):
        best = candidate
    else if proof is Counterexample(cex):
        reject_and_record_counterexample(candidate, cex)
    else:  -- Unknown or solver timeout
        break
emit(best, proof_certificate)
```

For an isolated pure bit-mapping region with valid entry precondition `P`, every candidate must satisfy the universal proof obligation:

```text
P(x) => defined(candidate, x) and candidate(x) = reference(x)
```

Key verification rules:

- `P(x)` captures valid input domains and active path facts.
- `defined(candidate, x)` includes every hardware precondition of candidate instructions (such as shift amount strictly less than word width, non-zero divisor, or alignment/mask guarantees).
- Spot-checking a finite sample of test inputs is **never** a substitute for universal verification over `P`.
- External behaviors remain governed by `behavior_boundary`; proving bit-value equality never authorizes deleting a side-effecting call, memory write, or `Drop`.
- Rewrites derived from already-verified algebraic identities can supply proof certificates directly; general candidates can be encoded as fixed-width bit-vector circuits and checked by an SMT solver for counterexamples. In counterexample-guided inductive synthesis (CEGIS), each counterexample constrains subsequent proposals while the global search budget strictly bounds compile time. Optimality claims are meaningful only relative to a fixed instruction grammar, search space, and target cost model. See [Souper](https://github.com/google/souper) for an SMT-based IR superoptimizer reference architecture.

#### Concrete Synthesis Walkthrough: `swap_bytes` and `different_bits`

1. **Extract pure `Region` for `swap_bytes(word: u16)`:**
   ```text
   Input:  x0 = Input(width=16, id=word)
   Output: Concat(Extract(x0, start=0, width=8), Extract(x0, start=8, width=8))
   Domain: P(x0) = true
   ```
2. **Baseline lowering (`reference`):**
   - `((x0 & 0x00FF) << 8) | ((x0 >> 8) & 0x00FF)` (always legal, 4 scalar ops).
3. **Candidate proposal (`x86_64` / `aarch64` target):**
   - `candidate(x0) = ror16(x0, 8)` (or `rev16(x0)` / `bswap16(x0)`).
4. **SMT-LIB translation (half-open `[lo, hi)` -> inclusive `[hi - 1, lo]`):**
   ```text
   (declare-const x0 (_ BitVec 16))
   (define-fun ref () (_ BitVec 16)
     (concat ((_ extract 7 0) x0) ((_ extract 15 8) x0)))
   (define-fun cand () (_ BitVec 16)
     ((_ rotate_right 8) x0))
   (assert (not (= cand ref)))
   (check-sat)  ;; unsat => universally equivalent over all 65,536 inputs!
   ```
5. **Cost comparison and commit:**
   - `unsat` confirms zero counterexamples; `cost(ror16) < cost(baseline)` commits `ror16(x0, 8)`.
   - On a target lacking 16-bit rotate/swap—or if the solver timed out with `unknown`—the synthesizer keeps the 4-op baseline seamlessly.
6. **Analogous rewrite for `different_bits(a, b)`:**
   - `(a and (not b)) or ((not a) and b)` matches the verified Boolean algebra identity for `bv_xor(a, b)` directly via an algebraic certificate—emitting a single hardware `xor` instruction with zero solver overhead.

### Zero-Width Elimination, Three Solver Entry Points, and Caching

#### Translating to Fixed-Width BV Solvers

External SMT bit-vector backends typically accept only strictly positive bit widths (`width > 0`):

- Eliminate zero-width concatenations, empty extractions, and `BitVec<0>` equalities algebraically **before** encoding remaining terms to SMT—while strictly retaining all original operand evaluations, dynamic endpoint checks, and resource cleanups outside the pure query.
- **Indexing translation:** SMT-LIB `extract` takes **inclusive** high and low bit indices `((_ extract hi_incl lo_incl) x)`, whereas Flurry's `bits[lo..hi]` is **half-open** (`[lo, hi)`). Translators must convert explicitly to `hi_incl = hi - 1, lo_incl = lo`, and must never pass a dynamic runtime `start` as a static SMT-LIB `extract` index. See [SMT-LIB FixedSizeBitVectors](https://smt-lib.org/theories-FixedSizeBitVectors.shtml).

#### Zero-Width Algebraic Normalization Rules (Pre-SMT)

Before constructing SMT-LIB fixed-width terms, the compiler applies the following complete zero-width elimination rewrite table inside the pure `Region` core:

| Pure DAG Node Involving `BitVec<0>` | Normalized Replacement | Boundary Obligation Preserved Outside Core |
|---|---|---|
| `Concat(Empty0, x)` | `x` | Evaluation of operands forming `Empty0` |
| `Concat(x, Empty0)` | `x` | Evaluation of operands forming `Empty0` |
| `Extract(x, k, width = 0)` | `Constant(0, 0)` | Evaluation of `x` and `k`, plus bounds check `0 <= k <= width(x)` |
| `Not(Empty0)` | `Constant(0, 0)` | Evaluation of operand forming `Empty0` |
| `And(Empty0, Empty0)` / `Or(Empty0, Empty0)` | `Constant(0, 0)` | Left-to-right evaluation of both operands |
| `Equal(Empty0, Empty0)` | `true` | Left-to-right evaluation of both operands |
| `ZeroExtend(Empty0, width = m)` (`m > 0`) | `Constant(m, 0)` | Evaluation of operand forming `Empty0` |

After running these rewrites to a fixed point, every remaining node inside the pure BV query has strictly positive width `> 0`, making SMT-LIB translation total without ever losing side effects or endpoint checks on empty slices.

#### Handling Dynamic Slice Offsets in SMT Queries and Target Selection

Because SMT-LIB `((_ extract hi_incl lo_incl) x)` requires **syntactic numeral constants** for `hi_incl` and `lo_incl`, a dynamic slice `x[start..(start + k)]` (where `k` is a positive compile-time width and `start` is a runtime integer proven to satisfy `start <= width(x) - k`) cannot be emitted as a literal `extract` on `start`. Instead, the translator encodes it via logical right shift followed by a constant low-bit extraction:

```text
-- Encoding `x[start..(start + k)]` for `x: BitVec<N>`, static `k > 0`,
-- under proved domain precondition `P: 0 <= start <= N - k`:
(declare-const x (_ BitVec N))
(declare-const start (_ BitVec N))
(assert (bvule start (_ bv<N - k> N)))
(define-fun dyn_slice () (_ BitVec k)
  ((_ extract <k - 1> 0) (bvlshr x start)))
```

Key soundness properties of this encoding:

1. **Precondition-guarded shift:** Because `start <= N - k < N`, the shift amount is guaranteed strictly less than `N`, preventing undefined over-shift behavior in both SMT semantics and target machine instructions.
2. **Target instruction synthesis:** When a target ISA provides a variable-offset bit-field extract instruction (such as x86 BMI1 `bextr`), the synthesizer can propose and prove `bextr(x, start, k)` equivalent to `dyn_slice` under `P`; when the target lacks such an instruction, it retains the shift-and-mask baseline.
3. **Zero-width dynamic slices (`k == 0`):** Handled prior to SMT encoding by the zero-width rule (`Extract(x, start, 0) -> Constant(0, 0)`), while preserving the endpoint proof/check `0 <= start <= N` in the outer boundary.

#### Three Distinct Verification Entry Points

Although all three compiler subsystems may share low-level BV encoding utilities, their semantic responsibilities and diagnostic channels remain strictly separated:

| Compiler Entry Point | Judgment Responsibility |
|---|---|
| **PTC BV theory** | Fixed-width type-level propositions and bit-representation pattern set relations (`exhaustiveness`, `not` complements) |
| **Synthesis candidate verification** | Definedness and bit-level equivalence of replacement candidates inside isolated synthesis regions |
| **Program specification verification** | Program state, memory safety, resource obligations, and user-written `requires` / `ensures` / `assumes` contracts |

Crucial non-conflation rules:

- Internal synthesis verification capabilities never silently expand `safe`'s automatic program-proof boundary, nor do they force ordinary `BitVec` code into `verified` mode.
- **PTC `Unknown`**, **synthesis candidate `Unknown`** (silent fallback to baseline), and **unproved program verification obligations** are three distinct outcomes that must never substitute for one another.

#### Synthesis Cache Keys

A cached synthesis result and its proof certificate may be reused **only** when every component of the cache key matches:

```text
SynthesisCacheKey = hash(
    canonical_region_dag_digest,
    concrete_input_and_output_widths,
    normalized_domain_precondition_P,
    target_isa_and_feature_flags,
    cost_model_id_and_parameters,
    verifier_and_solver_version,
)
```

1. Canonicalized bit-mapping graph structure;
2. Concrete bit widths;
3. Normalized entry domain precondition `P`;
4. Target ISA semantics and enabled hardware feature flags;
5. Cost model identifier and parameters;
6. Verifier / solver version.

A previously failed or timed-out search entry records only that no winning candidate was found under that budget—it never proves that no better implementation exists.

#### Proof Certificate Retention and Cross-Build Auditability

When a candidate replacement wins under the target cost model, the compiler records a lightweight proof certificate alongside the cached rewrite:

- **Algebraic-rule certificates** record the exact verified identity ID (e.g., `bv_xor_from_and_or_not`, `bv_swap_bytes_16`) plus the verified widths and domain conditions, allowing instant replay without re-invoking an SMT solver.
- **SMT-verified certificates** record the canonicalized SMT-LIB query hash, solver identity/version, and `unsat` verdict so incremental builds can audit cache integrity and invalidate automatically if solver semantics or target ISA models are updated.
- **Baseline entries** require no external solver certificate because the baseline lowering is correct by construction from the formal operator definitions.

#### Diagnostic Taxonomy Across Compiler Phases

| Failure / Outcome | Owning Subsystem | User-Facing Effect |
|---|---|---|
| **Literal out of range (`let b: BitVec<4> = 16`)** | Type checking / literal domain check | Hard compile error with target width and valid range `0..=15`. |
| **Width mismatch (`BitVec<4> and BitVec<8>`)** | Type checking | Hard compile error pointing to both operand widths. |
| **Forbidden direct narrowing (`BitVec<16>.as(u8)`)** | Type checking | Hard compile error suggesting explicit slicing (`[0..8].as(u8)`). |
| **Static out-of-bounds index or empty slice (`bits[17..17]`)** | Static bounds check | Hard compile error citing `0 <= lo <= hi <= width`. |
| **Dynamic slice missing bounds proof** | Program verification | Verification/contract error (requires `assumes`, `requires`, or runtime check). |
| **Whole-object `'bitvec` on padded struct** | Initialization / representation check | Safe-mode error; instructs reading defined fields or satisfying full-init contract. |
| **PTC BV solver `Unknown`** | Propositional type constraints | Type-level constraint diagnostic; cannot be satisfied by synthesis fallback. |
| **Synthesis solver `Unknown` or budget exhausted** | Program synthesis (`bitvec_opt`) | **Silent safe fallback** to verified baseline lowering (never a compile error). |

### Acceptance Invariants

Compiler implementations and test suites must enforce five non-negotiable invariants:

1. **Semantic preservation:** On every valid input, baseline lowering matches the algebraic definition bit-for-bit, synthesis never alters observable results, and no accepted candidate introduces undefined execution.
2. **Full boundary coverage:** Test suites cover zero-width `BitVec<0>`, exact machine-word boundaries (`W - 1`, `W`, `W + 1`), cross-word concatenations and extractions, unused trailing padding bits after `not`, and dynamic slice start offsets.
3. **Snapshot and overlap soundness:** Captured `BitVec` snapshots never change when source places are mutated, and overlapping slice self-writes always capture the complete right-hand side before modifying target bits.
4. **Safe fallback and cache isolation:** Solver timeouts and `Unknown` outcomes unconditionally emit legal baseline code; cached candidates are never reused across mismatched targets, features, or input domains.
5. **Effect and encoding discipline:** Constant-folding a `BitVec` result never deletes required operand calls, reads, bounds failures, or `Drop` cleanups; equal-width reinterpretation never bypasses restricted enum/type encoding contracts.
