# Literals

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/basics/literals.md)

## Introduction

Literals are fixed constant values written directly in Flurry source code and serve as the elementary building blocks of expressions and patterns.

Every literal has a well-defined native type in Flurry's type system (for example, integer literals have compile-time type `Integer`, floating-point literals have type `Float`, and string literals have type `str`). How each literal's type inhabits the compile-time universe (`U₁`) or runtime universe (`U₀`), and how compile-time literal values **splice** into runtime representations, follows Flurry's general cross-stage rules described in [Primitive Types](./primitives.md) and [Cross-Stage Value Passing](../comptime/quoting-and-splicing.md). When an unsuffixed numeric literal enters a runtime context and bidirectional inference cannot determine a narrower or wider fixed-width type, integer literals default to `i32` and floating-point literals default to `f64`.

Integer, floating-point, character, and string literals may carry an immediately adjacent identifier **suffix**, such as `23u32`, `1.5f32`, `"msg"c`, or `"data"b`. Runtime suffixes use `LiteralInto<suffix, Result>` and comptime suffixes use `ComptimeLiteralInto<suffix, Result>`. In both contexts, the target result type is inferred jointly from surrounding type context and candidate implementations (see [Syntax Protocols](../traits/protocols.md)).

Syntactic constructs that are often searched alongside literals—`()`, `null`, `_`, and `undefined`—are not literals and are specified in [Unit, `null`, Wildcard, and `undefined`](./unit-null-undefined.md).

---

## Grammar

```text
literal -> integer | float | char | str | bool | symbol

integer -> decimal | binary | octal | hex
decimal -> digit (digit | _)*
binary  -> 0b (bindigit | _)*
octal   -> 0o (octdigit | _)*
hex     -> 0x (hexdigit | _)*

float -> digits . digits
       | digits . digits exp
exp   -> (e | E) (+ | -)? digits

char -> ' char_body '
str  -> " str_body "

bool -> true | false
symbol -> . id

literal_suffix -> (integer | float | char | str) id

raw_str -> @builtin.str.raw { raw_source }
    | @builtin.str.raw_aligned { raw_source }
```

Escape sequences are defined formally below. For complete enclosing grammar productions, see [grammar/syntax](../grammar/syntax).

---

## Formal Specification

### Native Literal Types

| Literal Form | Native Type | Universe Status |
|--------------|-------------|-----------------|
| Integer (`42`, `0xFF`, `0b1010`, `0o777`) | `Integer` | Compile-time only (`U₁`); splices to fixed-width integers (default `i32`) |
| Float / scientific notation (`3.14`, `1.0e-6`) | `Float` | Compile-time only (`U₁`); splices to `f32`/`f64` (default `f64`) |
| String (`"..."`) | `str` | Same-named across `U₁` and `U₀` (proxy) |
| Character (`'...'`) | `char` | Fixed Unicode scalar value |
| Boolean (`true` / `false`) | `bool` | Primitive boolean |
| Symbol (`.id`) | `Symbol` | Same-named across `U₁` and `U₀` (proxy) |

Universe membership and splicing mechanics are governed by [Primitive Types](./primitives.md). Type names are provided via their respective packages and preludes; automatic and explicit import scopes are specified in [Built-in Packages](../code-organization/builtin-packages.md).

---

### Integer Literals

Integer literals represent exact arbitrary-precision values of compile-time type `Integer`:

- **Decimal literals** begin with an ASCII decimal digit (`0`–`9`). Underscores (`_`) may be inserted freely after the leading digit, including consecutive underscores (e.g., `1_000_000`, `1__000`). A token beginning with `_` such as `_23` is **not** an integer literal (it is parsed outside the integer production—specifically `_` followed by digits rather than a valid numeric literal).
- **Radix prefixes:** Binary, octal, and hexadecimal literals use **lowercase** prefixes `0b`, `0o`, and `0x` respectively. Uppercase prefixes (`0B`, `0O`, `0X`) are not valid.
- **Hexadecimal letter casing consistency:** In a hexadecimal literal, once all `_` separators are removed, all alphabetic hex digits (`a`–`f` / `A`–`F`) must be **consistently all lowercase or all uppercase** (e.g., `0xFF_23` and `0xabcd` are valid; mixed `0xAbCd` is rejected).
- **Sign handling:** A leading `-` is the unary prefix negation operator, **not** part of the integer literal itself (and is distinct from the whitespace-separated infix subtraction operator ` - `).

```flurry
-- Valid integer literals
let dec = 1_000_000;
let bin = 0b1010_1010;
let oct = 0o755;
let hex_upper = 0xDEAD_BEEF;
let hex_lower = 0xdead_beef;
let negated = -42;

-- Rejected integer literals
-- let bad_hex = 0xDeadBeef; -- mixed uppercase and lowercase hex digits
-- let bad_prefix = 0XFF;    -- uppercase radix prefix
```

---

### Floating-Point Literals

Floating-point literals represent compile-time values of type `Float`:

- **Required form:** `digits.digits`, optionally followed by a scientific-notation exponent `(e | E) (+ | -)? digits`.
- **Mandatory digits on both sides of `.`:** Shorthand forms such as `1.`, `.5`, or `1e6` are **rejected**. An exponent must follow a complete decimal fraction with digits on both sides of the decimal point (write `1.0e6`, `0.5`, `1.0`).
- **No whitespace inside exponents:** No whitespace may appear between the fractional digits, `e` / `E`, the optional `+` / `-` sign, and the exponent digits.
- Underscores `_` may appear within digit groups for readability (e.g., `1_234.567_89`).

```flurry
-- Valid floating-point literals
let pi = 3.14159;
let eps = 1.0e-6;
let big = 6.022E+23;
let readable = 1_234.567_89;

-- Rejected floating-point literals
-- let no_frac = 1.;    -- missing digits after '.'
-- let no_int = .5;     -- missing digits before '.'
-- let int_exp = 1e6;   -- missing decimal fraction before exponent
```

---

### Literal Suffixes (`LiteralInto`)

Built-in typed literals and custom suffixes follow the same rules. The examples below use the runtime protocol. At compile time, query the independently bound `ComptimeLiteralInto` with the same arguments. A missing witness for one definition cannot be supplied by the other.

- **Applicable literal kinds:** Suffixes may be attached to **integer**, **floating-point**, **character**, and **string** literals. (Boolean and symbol literals do not take literal suffixes.)
- **Protocol resolution:** A suffixed literal `lit id` uses the literal's native type `S` (`Integer`, `Float`, `char`, or `str`) as the subject type, queries `LiteralInto<.id, R> for S` at runtime or `ComptimeLiteralInto<.id, R> for S` at compile time, and invokes the selected `literal_into` method.
- **Target type inference and ambiguity:** The result type `R` is inferred jointly from the surrounding expected type context and the selected protocol's candidates.
  - If no unique valid solution exists, the compiler reports an ambiguity error.
  - Pending (unresolved) candidates must **never** be treated as non-existent; resolution suspends or reports incompleteness according to Flurry's candidate-solving rules.
- **Single-layer suffix rule:** A literal accepts **at most one** suffix identifier. For example, `100u32px` is lexed as the integer `100` with the single suffix identifier `u32px`, **not** as two chained suffixes `u32` followed by `px`.
- **Custom suffixes and overloading on result type:** Any library or user package may introduce custom suffixes by implementing `LiteralInto<.my_suffix, TargetType>` for `Integer`, `Float`, `char`, or `str` (subject to standard coherence rules). A single suffix may support multiple result types when each corresponds to a distinct full trait instance `LiteralInto<.suffix, R1>`, `LiteralInto<.suffix, R2>`, disambiguated by contextual typing.

```flurry
let count = 23u32;        -- LiteralInto<.u32, u32> for Integer
let ratio = 2.718f32;     -- LiteralInto<.f32, f32> for Float
let c_str = "path"c;      -- LiteralInto<.c, ...> for str
let bytes = "data"b;      -- LiteralInto<.b, ...> for str
```

#### Step-by-Step Resolution of `lit id`

When the elaborator encounters a suffixed literal `lit id`:

1. **Determine native literal subject type `S`:** `Integer` for integers, `Float` for floats, `char` for characters, or `str` for strings.
2. **Form the protocol query:** Create a fresh inference variable `R` (constrained by any expected type from the enclosing expression, annotation, or function parameter) and query the context's protocol for `S` with arguments `.id` and `R`.
3. **Probe candidates in isolation:**
   - If exactly one implementation of the selected protocol matches, commit that candidate and elaborate `lit id` into its `literal_into` call.
   - If multiple distinct `R` implementations match and the enclosing context does not disambiguate them, emit an **ambiguity diagnostic**.
   - If one or more candidates remain **pending** (waiting on unresolved inference variables or sibling arguments), suspend rather than treating pending candidates as absent.
4. **Enforce single-suffix lexing:** Because `100u32px` lexes as `(100, .u32px)`, it queries `LiteralInto<.u32px, R> for Integer` directly rather than chaining `LiteralInto<.u32, ...>` and `LiteralInto<.px, ...>`.

#### Example: Defining a Custom Domain Suffix

```flurry
newtype Milliseconds = u64;

impl LiteralInto<.ms, Milliseconds> for Integer {
    fn literal_into(comptime value: Integer) -> Milliseconds {
        value.as(u64).as(Milliseconds)
    }
}

fn timeout_budget() -> Milliseconds {
    250ms
}
```

If another type `Seconds` also implements `LiteralInto<.ms, ...>` (or a shared suffix like `.zero` targets two types `A` and `B`), contextual typing selects the unique instance automatically:

```flurry
-- Valid: expected type disambiguates multiple LiteralInto<.unit, R> instances
let a: TypeA = 1unit;
let b: TypeB = 1unit;

-- Rejected if both LiteralInto<.unit, TypeA> and LiteralInto<.unit, TypeB> exist:
-- let ambiguous = 1unit; -- static error: ambiguous LiteralInto candidate
```

---

### Character and String Literals

- **Character literals (`'...'`):** Enclosed in single quotes and must contain **exactly one Unicode scalar value** (either a literal character or a valid escape sequence). Type is `char`.
- **String literals (`"..."`):** Enclosed in double quotes, UTF-8 encoded, with native type `str`.

#### Escape Sequences

Character and string literals share the exact same set of escape sequences:

| Escape Sequence | Meaning |
|-----------------|---------|
| `\\` | Backslash (`\`) |
| `\'` | Single quote (`'`) |
| `\"` | Double quote (`"`) |
| `\n` | Line feed (`U+000A`) |
| `\r` | Carriage return (`U+000D`) |
| `\t` | Horizontal tab (`U+0009`) |
| `\0` | NUL character (`U+0000`) |
| `\$` | Literal dollar sign (`$`) |
| `\x{H...H}` | Unicode scalar value specified by 1 to 6 hexadecimal digits |

Any other sequence beginning with `\` is a **compile-time error**. Likewise, a `\x{...}` escape whose code point falls outside the valid Unicode scalar range (e.g., UTF-16 surrogates `U+D800..=U+DFFF` or values above `U+10FFFF`) is rejected.

#### Adjacent String Literal Concatenation

Two or more string literals separated **only by whitespace** (spaces, tabs, newlines, or comments) are automatically merged into a single string literal:

```flurry
let lyrics = "say you, " "say me";
let multiline = "first line\n"
    "second line";
```

#### Compile-Time String Interpolation

String literals support **compile-time-only** interpolation using `$name` or `${expr}`:

- Only `$` introduces interpolation; bare `{` and `}` without a leading `$` are ordinary literal characters and do not need escaping. To include a literal `$`, write `\$`.
- Every interpolated expression must evaluate to a **compile-time value**; runtime values are not accepted in string literal interpolation.
- Semantically, a string literal containing one or more interpolations desugars to an equivalent call to `std.fmt.comptime_format`.

```flurry
const VERSION: str = "0.1.0";
const BANNER: str = "Flurry $VERSION";
const HELLO: str = "hello";
const WORLD: str = "world";
const PAIR: str = "${HELLO}, ${WORLD}";
const LITERAL_BRACES: str = "{not interpolated}, price \$5";
```

#### Raw Strings (`@builtin.str.raw` and `@builtin.str.raw_aligned`)

Raw strings are provided via built-in construction macros (see [Construction Macros](../macro/construction-macro.md)):

- **`@builtin.str.raw { ... }`:** Preserves the raw source text inside `{ ... }` verbatim without interpreting escape sequences or `$` interpolation.
- **`@builtin.str.raw_aligned { ... }`:** Performs indentation normalization on multiline raw text:
  1. Skips an initial blank first line (if present immediately after `{`).
  2. Computes the longest common leading horizontal indentation shared by all non-empty lines and strips that prefix from every line so the text is left-aligned.
  3. If the line containing the closing `}` consists solely of indentation whitespace, strips that trailing indentation line while **preserving the newline at the end of the preceding content line**.

```flurry
const RINGS = @builtin.str.raw {
    Three rings for the Elven-kings under the sky
}

const ALIGNED_RINGS = @builtin.str.raw_aligned {
    Three rings for the Elven-kings under the sky
      Seven for the Dwarf-lords in their halls of stone
};
```

In `ALIGNED_RINGS`, the first line begins with zero leading spaces and the second line retains its two spaces of relative indentation.

#### Walkthrough of `@builtin.str.raw_aligned` Indentation Stripping

Given source lines inside `@builtin.str.raw_aligned { ... }`:
1. The blank line immediately following `{` is discarded.
2. Line 1 has 4 leading spaces (`"    Three rings..."`) and Line 2 has 6 leading spaces (`"      Seven for..."`). The minimum common horizontal indentation across all non-empty lines is **4 spaces**.
3. Stripping 4 leading spaces yields:
   - `"Three rings for the Elven-kings under the sky\n"`
   - `"  Seven for the Dwarf-lords in their halls of stone\n"`
4. The closing line (`"};"`) contains only indentation whitespace prior to `}`, so its indentation is removed while the trailing `\n` from Line 2 is retained.

#### Numeric Splicing and Range Verification

Because unsuffixed numeric literals begin life in `U₁` with arbitrary-precision type `Integer` or compile-time `Float`, contextual typing checks exact representability when splicing into runtime fixed-width types:

```flurry
-- Valid: 255 fits in u8; -128 fits in i8
let max_byte: u8 = 255;
let min_sbyte: i8 = -128;

-- Valid: compile-time arithmetic stays arbitrary precision in U₁ before splicing
const BIG_SHIFT: Integer = 1 << 200;
const REDUCED: u32 = (BIG_SHIFT / (1 << 192)).as(u32); -- 256u32

-- Rejected: 256 does not fit in u8
-- let overflow_byte: u8 = 256;

-- Rejected: negative literal cannot splice into unsigned u32
-- let bad_unsigned: u32 = -1;
```

This avoids intermediate silent truncation during compile-time constant folding while ensuring every runtime binding receives a verified fixed-width value.

#### Summary of String Forms and Processing

| Form | Escapes Interpreted? | `$` Interpolation? | Indentation Stripped? | Adjacent Merge? |
|------|----------------------|--------------------|-----------------------|-----------------|
| `"..."` | Yes (all 9 escapes) | Yes (comptime only) | No | Yes (whitespace-separated) |
| `"..."suffix` | Yes | Yes (before suffix) | No | Per literal token |
| `@builtin.str.raw { ... }` | No (verbatim) | No | No | No |
| `@builtin.str.raw_aligned { ... }` | No (verbatim) | No | Yes (common leading horizontal whitespace; skips blank first line & pure-indent closing line) | No |

```flurry
-- Rejected: unknown escape sequence
-- let bad_escape = "hello \q world";

-- Rejected: runtime variable inside compile-time string interpolation
-- fn bad_interp(user: str) -> str { "hello $user" }

-- Rejected: surrogate code point in Unicode escape
-- let bad_char: char = '\x{D800}';
```

---

### Boolean Literals

The boolean literals are the keywords `true` and `false`, both of type `bool`.

---

### Symbols (`.id`)

A symbol literal has the syntax `.id` and native type `Symbol`.

#### Core Properties

- **Compilation-unit identity:** Symbols with the same spelling within a compilation unit denote the exact same value.
- **First-class across stages:** `Symbol` has an independent type and value representation usable across runtime calls, `comptime` functions, constants, attributes, object keys, patterns, and normal-form value parameters.
- **Value semantics without implicit string coercion or ordering:**
  - `Symbol` implements `Once`, `Clone`, and `Copy` value semantics and can be copied and read through pointers.
  - A `Symbol` is **not** a `str`, and there is **no implicit conversion** between `Symbol` and `str`. To obtain the textual name `"ok"` from `.ok`, use the `'tag_name` take-view: `.ok'tag_name`.
  - Introducing `Symbol` does **not** define a `<` / `>` ordering relation between symbols; symbols support equality (`==`, `!=`) and pattern matching.
- **Exhaustiveness:** Because the domain of `Symbol` is open, a finite list of symbol patterns in a `match` expression does not cover all possible symbols and typically requires a wildcard `_` fallback arm.

```flurry
fn is_ready(tag: Symbol) -> bool {
    tag match {
        .ready => true,
        _ => false,
    }
}

comptime fn selected() -> Symbol { .ready }

test {
    let tag = .ready;
    assumes is_ready(tag);
    assumes tag != .waiting;
}
```

#### Contextual Disambiguation with Enum Variants

The dot-leading syntax `.name` is shared between `Symbol` literals and shorthand unit/payload enum variant references (such as `dispatch(.quit)`). Resolution follows a strict context-first rule:

1. If the enclosing call, operator protocol, type annotation, or other contextual input supplies an `enum` target type, the compiler acquires that target context first and resolves `.name` as a variant of that `enum`.
2. If the target context is not yet resolved during elaboration, the compiler **defers** defaulting `.name` to `Symbol` rather than prematurely committing.
3. Only when no `enum` target context applies does `.name` resolve as a `Symbol` literal.

This preserves concise enum calls such as `dispatch(.quit)` while keeping `Symbol` values completely independent of any specific enum type.

| Context | Resolution of `.quit` | Reason |
|---------|-----------------------|--------|
| `let cmd: Command = .quit;` | `Command.quit` | Explicit enum annotation supplies target type |
| `dispatch(.quit)` where `fn dispatch(c: Command)` | `Command.quit` | Callee parameter supplies enum target type |
| `let tag = .quit;` (no enum context) | `Symbol` (`.quit`) | No enum target exists after elaboration settles |
| `let s: str = .quit;` | **Static error** | `Symbol` never implicitly converts to `str`; use `.quit'tag_name` |
| `.a < .b` | **Static error** | `Symbol` defines equality (`==`, `!=`), not ordering (`Ord`) |
| `tag match { .ready => 1, .waiting => 2 }` | **Static error** | Finite symbol arms do not exhaust open `Symbol` domain; add `_` |

#### Normal-Form Behavior

When a `Symbol` appears as a value argument inside a compile-time normal form (such as `LiteralInto<.u32, u32>` or a type-level application), it is retained directly as an ordinary normal-form value argument. It does **not** trigger head unfolding and does **not** introduce special-case head injectivity.

#### The `'tag_name` View

The `'tag_name` take-view extracts the `str` name corresponding to a `Symbol` without turning `Symbol` itself into a string type:

```flurry
fn describe(tag: Symbol) -> str { tag'tag_name }
const READY_NAME: str = .ready'tag_name;
```

Normative properties of `'tag_name`:

- **Single evaluation:** The operand expression is evaluated **exactly once**; side-effecting subexpressions, calls, or early exits (`!`, `?`, `return`) execute in standard expression order.
- **Stage and lifetime independence:** `'tag_name` works uniformly in two-phase calls, `const` definitions, normal-form string arguments, and staged parameter computation. The resulting `str` references shared read-only text and does **not** depend on the lifetime of any local `Symbol` variable.
- **Backend support:** The LLVM host backend supports `Symbol` literals, parameter passing, equality comparison, member literal patterns, pointer reads/writes, and `'tag_name` backed by shared private read-only text storage.
- **Enum compatibility:** `enum` values also support `'tag_name`, returning the declared variant name (including group paths for grouped variants) independently of the enum's underlying discriminant encoding. See [Enums](../type/user-defined-types/enums.md).

```flurry
-- Single evaluation preserved when operand has an early exit
fn maybe_describe(opt: ?Symbol) -> ?str {
    opt?'tag_name
}

-- Returned str outlives the local Symbol binding safely
fn detached_name() -> str {
    let local_sym = .transient_tag;
    local_sym'tag_name
}
```

---

## Common Examples

```flurry
-- Integers
42;
0b1010_1010;
0o777;
0xFF_23;
0xabcd;
1_000_000;
23u32;
-42;

-- Floating-point numbers
3.14159;
1.0e-6;
2.718f32;
1_234.567_89;

-- Characters
'a';
'\n';
'\x{3A3}';

-- Strings, escapes, concatenation, and suffixes
"Hello, Flurry!";
"line\nnext\tstop";
"cost \$5";
"say you, " "say me";
"path"c;
"data"b;

-- Compile-time interpolation
const VERSION: str = "0.1.0";
const BANNER: str = "Flurry $VERSION";
const HELLO: str = "hello";
const WORLD: str = "world";
const PAIR: str = "${HELLO}, ${WORLD}";

-- Raw strings
const RINGS = @builtin.str.raw {
    Three rings for the Elven-kings under the sky
}

const ALIGNED_RINGS = @builtin.str.raw_aligned {
    Three rings for the Elven-kings under the sky
      Seven for the Dwarf-lords in their halls of stone
};

-- Booleans and Symbols
true;
false;
.ok;
.error;
```

---

## Key Differences from Rust, Zig, C, and C++

| Language | Counterpart and Key Differences |
|----------|---------------------------------|
| **Rust** | Numeric suffixes select built-in numeric types; ordinary character and string literals do not accept custom conversion suffixes. Flurry resolves all suffixes through `LiteralInto<.id, R>`, selecting a complete trait instance jointly with target context. ([Rust literals](https://doc.rust-lang.org/reference/expressions/literal-expr.html)) |
| **Zig** | Compile-time numeric types (`comptime_int` / `comptime_float`) and explicit casts handle type selection, without a trait-based `LiteralInto` suffix protocol. ([Zig documentation](https://ziglang.org/documentation/master/)) |
| **C** | Built-in integer and floating-point suffixes select fixed numeric types; custom constructions use functions or preprocessor macros rather than trait-based suffix dispatch. ([C11 §6.4.4](https://www.open-std.org/jtc1/sc22/wg14/www/docs/n1570.pdf)) |
| **C++** | User-defined literals invoke overloaded literal operator functions; Flurry resolves suffixes via trait instances parameterized by subject type `S`, symbol suffix `.id`, and contextual result type `R`. ([C++ literal operators](https://eel.is/c++draft/over.literal)) |

---

## Runtime Implementation Guidance

1. **Splicing and suffix calls:** Literals originate as compile-time values (`U₁`); when entering runtime expressions (`U₀`), unsuffixed literals follow their type's [Splice rules](../comptime/quoting-and-splicing.md). Suffixed literals execute according to the call contract of the selected `LiteralInto.literal_into` method (which may fold at compile time or invoke runtime construction).
2. **Materialization:** Results representable directly as compile-time constants materialize into the target type's static layout; results requiring runtime construction (for example, allocating or validating conversions) preserve their conversion call rather than assuming every suffixed literal maps to read-only static data.
3. **Symbol representation:** Symbols maintain compilation-unit identity for identical names; runtime equality lowers to lightweight tag/ID equality while `'tag_name` projects to shared read-only UTF-8 text.
4. **Zero runtime suffix parsing:** All literal suffixes are fully resolved and eliminated during compilation; no suffix syntax or suffix string parsing exists at runtime.

---

## Compiler Implementation Guidance

1. **Lexing:** Tokenize integers (including `0b`/`0o`/`0x`, `_` separators, and single-case hex validation), floats (requiring digits on both sides of `.` and tightly attached exponents), characters and strings (validating escape sequences and segmenting `$` interpolations), boolean keywords, and symbol `.` + `id` tokens.
2. **Parsing and protocol lowering:**
   - `literal_suffix` preserves both the literal payload and the suffix identifier, allocating a result inference variable `R` for `LiteralInto<.id, R> for S`.
   - Candidate probing must be strictly isolated; once a unique candidate commits, elaborate into the corresponding `literal_into` call.
   - Adjacent string literals separated only by whitespace merge into a single string; interpolated strings rewrite to `std.fmt.comptime_format`.
   - `@builtin.str.raw` and `@builtin.str.raw_aligned` expand through the construction macro pipeline.
3. **Typing and splicing:** Assign each literal its native table type (`Integer`, `Float`, `str`, `char`, `bool`, `Symbol`). Apply general splice rules when crossing into runtime contexts, falling back to `i32` / `f64` for unconstrained unsuffixed numeric literals. Defer `.id` defaulting to `Symbol` while contextual enum expectations remain unresolved.
4. **Invariants:** Literal suffixes cannot stack twice (`100u32px` is one suffix `u32px`); identical symbol spellings within a compilation unit map to the same symbol identity.

---

## Appendix: Grammar Summary

```text
literal -> integer | float | char | str | bool | symbol

integer -> decimal | binary | octal | hex
decimal -> digit (digit | _)*
binary  -> 0b (bindigit | _)*
octal   -> 0o (octdigit | _)*
hex     -> 0x (hexdigit | _)*

float -> digits . digits (exp)?
exp   -> (e | E) (+ | -)? digits

bool -> true | false
symbol -> . id

literal_suffix -> (integer | float | char | str) id

escape -> \\ | \' | \" | \n | \r | \t | \0 | \$ | \x{ hexdigit+ }

raw_str -> @builtin.str.raw { raw_source }
    | @builtin.str.raw_aligned { raw_source }
```

### Quick Validation Checklist for Literal Forms

| Literal Check | Valid Example | Rejected Example |
|---------------|---------------|------------------|
| Decimal leading digit | `1_000` | `_23` (not an integer literal) |
| Lowercase radix prefix | `0b1010`, `0o755`, `0xFF` | `0B1010`, `0O755`, `0XFF` |
| Uniform hex digit case | `0xdead_beef`, `0xDEAD_BEEF` | `0xDead_Beef` (mixed case) |
| Digits on both sides of `.` | `1.0`, `0.5`, `1.0e6` | `1.`, `.5`, `1e6` |
| No whitespace in exponent | `1.0e-6` | `1.0 e-6`, `1.0e -6` |
| Single suffix layer | `23u32`, `"path"c` | Stacked suffixes (`100u32px` is one suffix `u32px`) |
| Valid escape sequence | `"\n\t\$\\\"\'\0\x{3A3}"` | `"\q"`, `'\x{D800}'` |
| Comptime-only interpolation | `"v$VERSION"` (const) | `"hi $runtime_name"` |
| Explicit `Symbol` → `str` | `.ok'tag_name` | `let s: str = .ok;` |
