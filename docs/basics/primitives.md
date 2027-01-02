# Primitive Types

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/basics/primitives.md)

Primitive types are the atomic, built-in types provided by Flurry. Every composite data structure—structs, enums, unions, tuples, containers, and slices—is ultimately constructed from these primitives and type constructors.

---

## Integer Types

Flurry provides fixed-width signed and unsigned integers alongside pointer-width integer types for indexing and memory sizes:

| Type | Bit Width | Signedness | Notes |
|------|-----------|------------|-------|
| `i8` / `u8` | 8-bit | Signed / Unsigned | `u8` is the standard byte representation |
| `i16` / `u16` | 16-bit | Signed / Unsigned | Fixed two's-complement / unsigned 16-bit integer |
| `i32` / `u32` | 32-bit | Signed / Unsigned | Unsuffixed integer literals default to `i32` when contextual type inference does not determine a width |
| `i64` / `u64` | 64-bit | Signed / Unsigned | Fixed 64-bit integer |
| `i128` / `u128` | 128-bit | Signed / Unsigned | Fixed 128-bit integer |
| `isize` / `usize` | Platform pointer width | Signed / Unsigned | `usize` is the preferred type for array indices, offsets, and collection sizes |

Signed integers use two's-complement representation. Arithmetic overflow, wrapping (`+%`, `-%`, `*%`), and saturating (`+|`, `-|`, `*|`) behavior are controlled explicitly via Flurry's operator protocols (see [Operators and Suffix Protocols](./operators.md)).

```flurry
let byte: u8 = 0xFF;
let count: usize = 1024;
let delta: i64 = -42;
let inferred_i32 = 42; -- defaults to i32 when no tighter context applies
```

---

## Floating-Point Types

Flurry provides two IEEE 754 binary floating-point types:

| Type | Standard | Precision |
|------|----------|-----------|
| `f32` | IEEE 754 binary32 | Single precision (32-bit) |
| `f64` | IEEE 754 binary64 | Double precision (64-bit); default fallback for unsuffixed float literals |

Special IEEE 754 values are accessed as associated items on the type itself, such as `f64.NaN` and `f64.Infinity` (and similarly on `f32`):

```flurry
let pi: f64 = 3.141592653589793;
let ratio: f32 = 0.5f32;
let not_a_number: f64 = f64.NaN;
let pos_inf: f64 = f64.Infinity;
```

### Float-to-Integer Conversions

All safe floating-point-to-integer `.as(Int)` casts (`i8`, `i16`, `i32`, `i64`, `i128`, `isize`, `u8`, `u16`, `u32`, `u64`, `u128`, `usize`) have unified **saturating semantics** across `comptime` evaluation and every runtime optimization level (`-O0` through `-O3`):

- `NaN` converts to `0`.
- Values less than or equal to `Int.MIN` (including `-Infinity`) saturate to `Int.MIN`.
- Values greater than or equal to `Int.MAX` (including `+Infinity`) saturate to `Int.MAX`.
- Finite in-range values truncate toward zero.

Safe `.as(Int)` casts must **never** emit unchecked LLVM `fptosi`/`fptoui` instructions that produce `poison`/UB on out-of-range inputs or `NaN`. Fast unchecked conversions are separated into explicit `unsafe` methods (such as `to_int_unchecked`).

---

## Boolean Type

`bool` has exactly two values: `true` and `false`. It is used for conditional branching (`if`, `when`, `while`) and logical operations (`and`, `or`, `not`).

```flurry
let ready: bool = true;
let can_proceed = ready and not is_blocked;
```

Flurry does not implicitly coerce integers or pointers to `bool`; conditions must evaluate to `bool` (or use pattern matching such as `if x is pat do ...`).

---

## Character Type

`char` represents a single **Unicode scalar value** (any Unicode code point outside the surrogate range `U+D800..=U+DFFF`) and typically occupies 32 bits in memory.

```flurry
let ascii_a: char = 'a';
let hanzi: char = '中';
let newline: char = '\n';
```

For character literal escape sequences and Unicode escapes, see [Literals](./literals.md).

---

## `void`

`void` is the unit type, inhabited by a single value `()`. It indicates that a function or expression completes without returning a meaningful data payload.

- Functions that return `void` may omit `-> void` in their signature.
- Because `void` has only one inhabitant, it carries zero runtime size in storage layouts.

```flurry
fn log_ready() {
    -- Implicitly returns `void`
    ()
}

fn explicit_void() -> void {
    ()
}
```

See also [Unit, `null`, Wildcard, and `undefined`](./unit-null-undefined.md).

---

## Pointer Types

`*T` is a pointer to a value of type `T`, with the same bit width as `usize`.

- Address-of uses postfix `.ref`; dereferencing uses postfix `.*`.
- Field pointer projection, sequential aliasing rules, access eligibility, and method receiver adaptation are governed by [Pointers](../resource-management/pointers.md) and [Receiver Adaptation](../type/receiver-adaptation.md).
- Performing pointer operations must additionally satisfy the applicable program contracts (such as reachability, initialization, or `unsafe` requirements).

```flurry
var counter: u64 = 10;
let ptr: *u64 = counter.ref;
let current: u64 = ptr.*;
```

Note that Flurry has **no compile-time pointers**: inside the compile-time universe (`U₁`), methods use value-reference `self` semantics rather than `*T` pointers.

---

## Universes, Proxies, and Splice

Flurry separates computation into the **compile-time universe (`U₁`)** and the **runtime universe (`U₀`)** (see [Cross-Stage Value Passing](../comptime/quoting-and-splicing.md)). Relative to these two universes, primitive and built-in types fall into two primary categories:

1. **Compile-time only (`U₁` only):** The type exists exclusively in the compile-time universe. When a value of such a type enters a runtime context, the type's **splice** rule lowers it to an appropriate **runtime type** (which need not share the compile-time type's name).
2. **Same-named across both universes (`U₁` and `U₀`):** The same type name exists in both universes; the runtime counterpart is called its **proxy**. When a compile-time value of such a type is spliced into runtime code, the resulting runtime value has the **same-named proxy type**.

Literals and `comptime` computation results entering runtime expressions are the most common situations where splicing occurs. The exact splice target type, range checks, and fixed-width selection are determined by Flurry's general type rules and bidirectional inference rather than ad-hoc per-name special cases.

**Illustrative examples** (these are instances of the general universe/splice mechanism, not special-cased language rules for these names):

| Type | Universe Category | Notes |
|------|-------------------|-------|
| `Integer` | Compile-time only | Arbitrary-precision integer; the native type of unsuffixed integer literals |
| `Float` | Compile-time only | Arbitrary-precision / compile-time floating-point type of unsuffixed float and scientific-notation literals |
| `str` | Same-named in both universes | UTF-8 string slice / compile-time string |
| `Symbol` | Same-named in both universes | Interned symbol literal (`.identifier`) |
| `Type` | Compile-time only (type level) | The type of types; drives generics, type factories, and reflection |

When an unsuffixed numeric literal enters a runtime context and contextual type inference cannot constrain it to a specific fixed-width type, `Integer` defaults to `i32` and `Float` defaults to `f64`. Explicit type suffixes (such as `42u64` or `1.5f32`) select a specific fixed-width target directly. See [Literals](./literals.md).

---

## Prelude Visibility and Path Resolution

`builtin.prelude` is imported by default into all other packages, exposing primitive types and core built-in items under their short names. By contrast, `std.prelude` is **not** imported automatically and must be brought into scope explicitly with:

```flurry
use std.prelude.*;
```

Whether a short name resolves depends strictly on the exported members of the active preludes and standard lexical/module name resolution; every built-in item can also be referenced via its full dot-separated module path. See [Built-in Packages](../code-organization/builtin-packages.md).

---

## Local Type Inference

Flurry supports local type inference within function bodies and expressions:

- On `let` and `var` bindings, the type annotation may be omitted whenever the initializer (together with downstream usage within the local scope) uniquely determines the type.
- Function signatures (parameters and non-`void` return types) and `struct` field declarations require explicit type annotations so interfaces remain self-documenting and support independent checking.

```flurry
let x = 42;           -- inferred (defaults to i32 if unconstrained)
let y: f64 = 3.14;    -- explicitly annotated as f64
let s: str = "hi";    -- explicitly annotated as str
```

When an explicit annotation is present, it guides bidirectional inference for the right-hand side—for instance, `let byte: u8 = 42;` splices the compile-time `Integer` literal `42` directly into `u8` with compile-time range verification.
