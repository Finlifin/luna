# 01. Values, Bindings, and Expressions

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/01-values-bindings-and-expressions.md)

Flurry's surface syntax is built around four uniform rules: dot-separated paths (`a.b.c`), postfix value chains (`val.as(u64)`), prefix type constructors (`*T`, `?T`, `!E T`), and whitespace-delimited binary operators (`a + b`). Learning these rules up front makes every subsequent construct—structs, pattern matching, errors, and generics—read predictably from left to right.

In this chapter you will learn how bindings (`let`, `var`, `const`), primitive values, comments, semicolons, infix operators, expression blocks (`do { ... }`), and explicit conversions (`.as(T)`) work together.

## Comments and Semicolon Elision

Flurry uses `--` for line comments and nestable `{- ... -}` for block comments. It does not use `//` or `/* */`, keeping `/` exclusively for division and suffixed operators.

```flurry
-- Single-line comment
{- Multi-line block comment
   {- Nested block comments are valid -}
   Still inside the outer comment -}
```

Statements inside a block are separated by semicolons `;`, with one strict elision rule: **when a statement or item ends with a closing brace `}`, omit the trailing semicolon** (never write `};`).

```flurry
use std.prelude.*;

fn greet(flag: bool) {
    let message = if flag {
        "ready"
    } else {
        "waiting"
    }                          -- ends with '}': no semicolon
    println("{}", message);    -- ends with ')': semicolon required
}

-- Rejected: redundant semicolon after a brace-terminated statement
-- let bad = if flag { 1 } else { 2 };
```

Inside comma-separated lists—such as function arguments, struct fields, tuple elements, and `match` arms—items are separated by commas `,`, not semicolons.

## Bindings: `let`, `var`, and `const`

Every local binding must have an explicit initializer expression. Flurry distinguishes three everyday binding forms:

| Keyword | Phase | Whole-Value Reassignment | Typical Role |
|---|---|---|---|
| `let` | Runtime (or comptime) | Forbidden (`x = ...` rejected) | Default local binding |
| `var` | Runtime (or comptime) | Allowed (`x = ...`, `x += 1`) | Reassignable local variable |
| `const` | Compile time only | Forbidden | Named compile-time constant |

```flurry
const MAX_RETRIES: u32 = 3u32;

fn compute_total(base: u32) -> u32 {
    let step: u32 = 4u32;
    var acc: u32 = base;
    acc += step * MAX_RETRIES;
    acc
}
```

Two important rules apply to `let` and `var`:

1. **`let` restricts rebinding the name, not mutating interior storage.** Writing `let x = ...` forbids whole-value reassignment (`x = ...`) and compound assignment (`x += 1`) through `x`. Modifying a struct field (`x.field = ...`), mutating through a pointer (`x.ref.* = ...`), or calling a `*self` method remains controlled by the object's memory contract, not by `let` vs. `var`.
2. **Initializers are mandatory.** Writing `var count: u32;` without `= ...` is a compile-time error. Local type annotations may be omitted when the initializer or downstream context determines the type (`let count = 42u32;`).

```flurry
fn binding_errors() {
    let fixed = 10u32;
    -- Compile-time error: cannot reassign a `let` binding
    -- fixed = 20u32;
    -- fixed += 1u32;

    -- Compile-time error: missing initializer
    -- var uninit: u32;
}
```

### Shadowing

Declaring another `let` with the same name in the same block introduces a fresh binding rather than mutating the earlier one. The right-hand side is evaluated in the environment *before* the new binding enters scope:

```flurry
fn shadow_example() -> u32 {
    let count: u32 = 10u32;
    let count: u32 = count + 5u32; -- reads the outer `count` (10)
    count                          -- evaluates to 15
}
```

## Primitive Types and Literals

Flurry's core primitive types are exported by `builtin.prelude` (available automatically without an import):

- **Fixed-width integers:** `i8`, `i16`, `i32`, `i64`, `i128` (signed), `u8`, `u16`, `u32`, `u64`, `u128` (unsigned), and pointer-width `isize`, `usize`.
- **Floating-point numbers:** `f32` (32-bit IEEE 754) and `f64` (64-bit IEEE 754), with associated constants such as `f64.NAN` and `f64.INFINITY`.
- **Other scalars:** `bool` (`true`, `false`), `char` (single Unicode scalar value), `str` (UTF-8 string slice), `Symbol` (`.name`), and `void` (unit type whose sole value is `()`).

Unsuffixed integer literals begin with compile-time arbitrary-precision type `Integer` and splice to the expected runtime integer type (defaulting to `i32` when unconstrained) with compile-time range checks. Unsuffixed float literals default to `f64`.

```flurry
fn literals_demo() {
    let dec = 1_000_000;        -- i32 (unconstrained default)
    let byte: u8 = 255;         -- checked at compile time to fit u8
    let mask = 0xFF_00u32;      -- hex digits must be all-upper or all-lower
    let bits = 0b1010_0101u8;
    let perm = 0o755u16;
    let neg = -42;

    let pi = 3.14159;           -- f64 (must have digits on both sides of '.')
    let eps = 1.0e-6f32;
    let letter: char = 'λ';
    let text: str = "hello, " "flurry"; -- adjacent string literals merge
    let tag: Symbol = .ready;
    let unit: void = ();

    let _ = (dec, byte, mask, bits, perm, neg, pi, eps, letter, text, tag, unit);
}
```

Key literal rules enforced by the lexer and type checker:

- Hexadecimal letters must be uniformly uppercase (`0xDEAD_BEEF`) or uniformly lowercase (`0xdead_beef`); mixed case (`0xDeadBeef`) is rejected.
- Radix prefixes are lowercase only (`0b`, `0o`, `0x`).
- Float literals require digits on both sides of `.` (`0.5` and `1.0e6` are valid; `.5`, `1.`, and `1e6` are rejected).
- String literals support compile-time-only interpolation (`"v$VERSION"` or `"${MAJOR}.${MINOR}"` using `const` bindings); runtime formatting uses `format` and `println` (Chapter 05).
- Out-of-range splicing is rejected at compile time: `let bad: u8 = 256;` and `let bad_u: u32 = -1;` fail to compile.

## Whitespace-Sensitive Infix Operators and Logic

Flurry applies one lexical rule to the seven base binary operators `<`, `>`, `+`, `-`, `*`, `/`, `%` and their suffixed variants: **they are parsed as infix operators if and only if whitespace appears on both sides.**

This keeps nested generics (`Vec<Vec<u32>>`), unary negation (`-42`), and pointer types (`*u32`) completely unambiguous while enabling suffixed operator families:

| Operator Family | Examples | Meaning |
|---|---|---|
| Standard arithmetic | `a + b`, `a - b`, `a * b`, `a / b`, `a % b` | Checked arithmetic |
| Wrapping arithmetic (`%`) | `a +% b`, `a -% b`, `a *% b`, `a /% b` | Modular wrap-around |
| Saturating arithmetic (`\|`) | `a +\| b`, `a -\| b`, `a *\| b`, `a /\| b` | Clamps to `MIN` / `MAX` |
| Shifts & rotations | `a << 2u32`, `a >> 1u32`, `a <<< 3u32`, `a >>> 1u32` | Checked shifts; mod-width cyclic rotates |
| Concatenation (`+`) | `a ++ b` | `BitVec`, `String ++ str`, comptime lists/strings |
| Comparison | `a == b`, `a != b`, `a < b`, `a <= b`, `a > b`, `a >= b` | Relational predicates |

Boolean logic uses English keywords rather than C-style punctuation: `and`, `or`, and `not` (never `&&`, `||`, or `!`).

```flurry
fn operator_demo(a: u8, b: u8, ready: bool) -> bool {
    let wrapped = a +% b;
    let clamped = a +| b;
    let shifted = a << 2u32;
    -- Non-empty-postfix shifts bind tighter than == (prec 55 > 40)
    let matches_mask = shifted == 1u8 << 2u32;

    -- Compile-time error: missing whitespace around infix '+'
    -- let bad = a+b;

    -- Compile-time error: wrapping compound assignment does not exist
    -- var x = a; x +%= b; -- write `x = x +% b;` instead

    (wrapped <= clamped) and (matches_mask or not ready)
}
```

## Expression Blocks and `do { ... }`

Flurry does **not** use bare `{ ... }` as a statement block in expression position: an empty `{}` is an empty `meta.Object` literal. Whenever you need a standalone block expression or an inner lexical scope inside a function, write `do { ... }`.

The final expression without a trailing `;` supplies the block's value; if the last statement ends with `;` (or no value expression follows), the block evaluates to `()`.

```flurry
fn clamped_area(width: u32, height: u32, max_area: u32) -> u32 {
    let scaled = do {
        let raw = width * height;
        if raw > max_area { max_area } else { raw }
    }
    scaled
}
```

Notice that `let scaled = do { ... }` ends with `}`, so no trailing semicolon is placed after it.

## Explicit Conversions with `.as(T)`

Flurry does not implicitly widen or narrow fixed-width numeric types. Convert explicitly with the postfix `.as(T)` operator, which chains cleanly left-to-right with method calls and field accesses:

```flurry
fn combine_bytes(high: u8, low: u8) -> u32 {
    (high.as(u32) << 8u32) + low.as(u32)
}

fn ratio(hits: u32, total: u32) -> f64 {
    return 0.0 while total == 0u32;
    hits.as(f64) / total.as(f64)
}

-- Compile-time error: no implicit numeric widening from u8 to u32
-- fn bad_widen(b: u8) -> u32 { b }
```

Postfix `.as(T)` is also used for `newtype` wrap/unwrap conversions (Chapter 02) and explicit trait disambiguation (Chapter 06 and Chapter 16).

## Key Takeaways

- Use `--` for line comments and `{- ... -}` for nestable block comments; never `//`.
- Omit `;` after any statement or declaration ending in `}`; keep `;` on other statements.
- `let` prevents rebinding the name (not interior mutation); `var` allows reassignment; `const` defines a compile-time constant.
- Put whitespace on both sides of binary `+ - * / % < >` and suffixed operators (`+%`, `+|`, `<<`, `++`); use `and`, `or`, `not` for booleans.
- Use `do { ... }` for standalone expression blocks and `.as(T)` for explicit type conversions.

---

**Index:** [Tutorial Home](README.md) · **Next:** [02. Structs, Enums, Tuples, and Type Aliases](02-structs-enums-and-tuples.md)

**Authoritative References:** [Grammar Style](../docs/grammar/index.md) · [Lexical Structure](../docs/basics/lexical.md) · [Literals](../docs/basics/literals.md) · [Operators](../docs/basics/operators.md) · [Primitive Types](../docs/basics/primitives.md) · [Bindings and Assignment](../docs/resource-management/bindings.md)
