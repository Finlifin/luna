# Operators and Suffix Protocols

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/basics/operators.md)

## Introduction

Systems programming and numerical computing routinely require several distinct families of arithmetic and bit-level operations: checked/standard arithmetic, wrapping (modular) arithmetic, saturating arithmetic, broadcasting arithmetic for tensors and vectors, concatenation, shifts, and cyclic rotations. Introducing an isolated lexical token and an unrelated protocol trait for every variant inflates the grammar and blocks uniform generic programming.

Flurry builds directly on its **whitespace-separated infix operator (`separated op`)** lexical rule to endow the seven base binary operators—`<`, `>`, `+`, `-`, `*`, `/`, and `%`—with a unified **operator postfix** mechanism. The postfix string is passed as a compile-time `.postfix: str` parameter to the standard operator protocol traits. This single mechanism unifies concatenation (`++`), wrapping arithmetic (`+%`, `-%`, `*%`, `/%`), saturating arithmetic (`+|`, `-|`, `*|`, `/|`), broadcast arithmetic (`+.`, `-.`, `*.`, `/.`, `%.`), and shifts/rotations (`<<`, `<<<`, `>>`, `>>>`), while also giving libraries and users controlled, lexically unambiguous extensibility.

---

## Grammar

```text
separated_op_head         -> < | > | + | - | * | / | %
separated_op_postfix_char -> < | > | - | + | / | * | % | ^ | & | ! | # | . | |
separated_op              -> <ws> separated_op_head separated_op_postfix_char{0,4} <ws>
```

Here `<ws>` denotes a mandatory adjacent whitespace boundary (space, tab, newline, etc.); the lexer inspects these boundaries without consuming the surrounding whitespace as part of the operator token. A postfix contains `0` to `4` characters, so the total length of a `separated_op` token is `1` to `5` characters.

Infix expressions, compound assignments, and concatenation patterns in [grammar/syntax](../grammar/syntax) follow:

```text
-- Arithmetic and suffixed infix operators (all require whitespace on both sides)
infix -> ...
    | expr separated_plus_op expr
    | expr separated_minus_op expr
    | expr separated_star_op expr
    | expr separated_slash_op expr
    | expr separated_percent_op expr
    | expr separated_lt_op expr
    | expr separated_gt_op expr
    ...

-- Compound assignments (base forms only; no suffixed variants)
add_assignment -> expr += expr
sub_assignment -> expr -= expr
mul_assignment -> expr *= expr
div_assignment -> expr /= expr
rem_assignment -> expr %= expr

-- Concatenation pattern (++ is also a separated op requiring whitespace on both sides)
concat_pattern -> pattern ++ pattern
```

---

## Formal Specification

### Lexical Rules and Exceptions

1. **Whitespace boundary rule:** The lexer recognizes a sequence as a `separated op` carrying its `0..=4`-character postfix payload (yielding one of 7 token kinds) **only when** both the character immediately before the leading operator character and the character immediately after the last postfix character are whitespace. If either side touches a non-whitespace character, the sequence is **not** a `separated op` and falls back to tight token scanning:
   - In `Vec<Vec<i32>>`, `>>` touches `i32` on the left, so it lexes as two closing angle brackets rather than right shift.
   - In `-23`, `-` touches `23` on the right, so it lexes as unary minus.
   - In `a + -b`, `+` has whitespace on both sides while `-` touches `b` on the right, so this lexes as `SeparatedPlus("")` followed by unary `Minus`.
   - In `a +- b`, `+-` has whitespace on both sides, so it lexes as `SeparatedPlus("-")`.
   - In `*%{ ... }`, `%` is immediately followed by `{` rather than whitespace, so it does not form a `separated op`.
2. **Postfix alphabet and length limit:** Postfix characters must belong to the 13-character set `<>-+/*%^&!#.|`. At most 4 postfix characters are allowed (maximum 5 characters total). Any contiguous operator sequence with more than 4 postfix characters or containing characters outside this set is rejected as a `separated op`. Because `=` is **not** in the postfix character set, `<=`, `>=`, `+=`, `-=`, `*=`, `/=`, and `%=` remain completely orthogonal to `separated op`.
3. **Reserved lexical priority exceptions:** Two token prefixes **always** take strict precedence over `separated op` and are never interpreted as `-` with a postfix:
   - `--` (and any sequence starting with `--`): always starts a line comment.
   - `->`: always lexes as the `Arrow` token (used for function return types, lambda return types, and function type expressions).
4. **CMTT contextual pattern separator `-|`:** Because `|` is in the postfix alphabet, `-|` inside a CMTT contextual pattern type `< S -| x: T >` (and `< S -|>` when immediately closed) may lex as `SeparatedMinus("|")` or `SeparatedMinus("|>")`. Within `< ... >` contextual pattern type boundaries, the parser interprets `-|` as the CMTT context separator (and splits the trailing `>` to close `< ... >`). In ordinary expressions, `a -| b` is saturating subtraction; outer syntactic position disambiguates the two unambiguously.
5. **`++` in patterns:** Concatenation patterns `p ++ q` use the exact same `SeparatedPlus("+")` token and therefore require whitespace on both sides.
6. **Removal of wrapping compound assignments:** Flurry does **not** provide `+%=`, `-%=`, `*%=`, or `/%=`. Write wrapping or saturating updates explicitly as `x = x +% y` or `x = x +| y`. Standard compound assignments (`+=`, `-=`, `*=`, `/=`, `%=`) remain unchanged and do not accept postfixes.

#### Whitespace Disambiguation Matrix

The table below illustrates how the lexer classifies operator-like character sequences depending on immediate left/right adjacency and priority exceptions:

| Source Snippet | Left Boundary | Right Boundary | Lexical Classification |
|----------------|---------------|----------------|------------------------|
| `a + b` | Whitespace | Whitespace | `SeparatedPlus("")` — binary addition |
| `a +% b` | Whitespace | Whitespace | `SeparatedPlus("%")` — wrapping addition |
| `a +\| b` | Whitespace | Whitespace | `SeparatedPlus("\|")` — saturating addition |
| `a ++ b` | Whitespace | Whitespace | `SeparatedPlus("+")` — concatenation |
| `a +- b` | Whitespace | Whitespace | `SeparatedPlus("-")` — custom `-`-postfixed `+` |
| `a << 2u32` | Whitespace | Whitespace | `SeparatedLt("<")` — left shift |
| `a >>> 1u32` | Whitespace | Whitespace | `SeparatedGt(">>")` — rotate right |
| `Vec<Vec<i32>>` | Tight (`i32`) | Whitespace / delimiter | Two tight `>` tokens — generic close |
| `-23` | Delimiter / ws | Tight (`23`) | Unary `Minus`, then integer `23` |
| `a + -b` | `+` ws/ws; `-` ws/tight | `-` tight (`b`) | `SeparatedPlus("")`, then unary `Minus`, then `b` |
| `*self` | Delimiter / ws | Tight (`self`) | Prefix pointer `*`, then `self` |
| `*%{ ... }` | Tight / ws | Tight (`{`) | Non-separated `*` and `%`, then `{` |
| `a -- comment` | Whitespace | Whitespace | Line comment starting at `--` (priority exception) |
| `fn() -> u32` | Whitespace | Whitespace | `Arrow` token `->` (priority exception) |
| `< S -\| x: T >` | Whitespace | Whitespace | Lexes as `SeparatedMinus("\|")`; parsed as CMTT separator inside `< ... >` |
| `x += 1` | Whitespace | Whitespace | Compound assignment `+=` (`=` is outside postfix alphabet) |
| `a <= b` | Whitespace | Whitespace | Relational `<=` (`=` is outside postfix alphabet) |
| `a+b` | Tight (`a`) | Tight (`b`) | Not a `separated op` (syntax error for infix addition) |

---

### Operator Precedence and Associativity

A suffixed `separated op` inherits precedence from its leading character, with one critical refinement: **non-empty-postfix `<...` and `>...` operators** occupy their own precedence tier **`55`**—strictly higher than comparisons (`40`) and strictly lower than addition/subtraction (`60`). All infix arithmetic, shift, and suffixed operators are **left-associative**.

| Precedence | Category | Operators | Associativity |
|------------|----------|-----------|---------------|
| `10` | Logical implication | `==>` | Left |
| `20` | Logical / bitwise OR | `or` | Left |
| `30` | Logical / bitwise AND | `and` | Left |
| `35` | Pipeline | `\|>` | Left |
| `40` | Comparison & type relations | `==`, `!=`, `<` (empty postfix), `>` (empty postfix), `<=`, `>=`, `:`, `:-`, `matches` | Left |
| `50` | Function arrow | `->` | Right / arrow rules |
| `55` | Non-empty-postfix angle ops | `<<`, `<<<`, `>>`, `>>>`, and any other `<...`, `>...` with non-empty postfix | Left |
| `60` | Additive family (with postfixes) | `+`, `-`, `++`, `+%`, `-%`, `+\|`, `-\|`, `+.`, `-.`, and any other `+...`, `-...` | Left |
| `70` | Multiplicative family (with postfixes) | `*`, `/`, `%`, `*%`, `/%`, `*\|`, `/\|`, `*.`, `/.`, `%.`, and any other `*...`, `/...`, `%...` | Left |
| `80` | Union type | `\|` | Left |
| `90` | Prefix unary | `-expr`, `not expr`, etc. | Prefix |
| `100` | Calls & postfix control | `()`, `[]`, `{}`, `<>`, `#`, `!`, `?`, `match`, `do` | Postfix |
| `110` | Projection & take-view | `.`, `'` | Postfix |

Key consequences of this hierarchy:

- Because non-empty-postfix `<...` / `>...` sits at precedence `55`:
  - `a == b << 1` parses as `a == (b << 1)`.
  - `a + 1 << 2` parses as `(a + 1) << 2`.
- Because `++` begins with `+`, it resides uniformly in the additive family at precedence `60` (it does not occupy a separate tier at `70`).

#### Associativity and Mixed-Precedence Parse Trees

The table below shows exact parenthesization for mixed expressions combining comparisons, shifts, additive/concatenation operators, multiplicative operators, and unary prefixes:

| Source Expression | Canonical Parse Tree | Precedence Levels Involved |
|-------------------|----------------------|----------------------------|
| `a + b * c` | `a + (b * c)` | `60` (`+`) vs. `70` (`*`) |
| `a +% b -\| c` | `(a +% b) -\| c` | Both `60`, left-associative |
| `a *% b /\| c` | `(a *% b) /\| c` | Both `70`, left-associative |
| `a == b << 1u32` | `a == (b << 1u32)` | `40` (`==`) vs. `55` (`<<`) |
| `a + 1u32 << 2u32` | `(a + 1u32) << 2u32` | `60` (`+`) vs. `55` (`<<`) |
| `a << 1u32 >> 2u32` | `(a << 1u32) >> 2u32` | Both `55`, left-associative |
| `x ++ y ++ z` | `(x ++ y) ++ z` | Both `60`, left-associative |
| `-a * b` | `(-a) * b` | `90` (prefix `-`) vs. `70` (`*`) |
| `a + -b` | `a + (-b)` | `60` (`+`) vs. `90` (prefix `-`) |
| `not a or b and c` | `(not a) or (b and c)` | `90` (`not`) > `30` (`and`) > `20` (`or`) |
| `a \|> f \|> g` | `(a \|> f) \|> g` | `35` (`\|>`), left-associative |
| `p ==> q or r` | `p ==> (q or r)` | `10` (`==>`) vs. `20` (`or`) |
| `a.b + c'bitvec` | `(a.b) + (c'bitvec)` | `110` (`.` / `'`) vs. `60` (`+`) |

Notice how placing non-empty-postfix `<...` / `>...` at tier `55` eliminates the classic C precedence bug where `flags & mask == 0` or `x == y << 1` binds the comparison tighter than the bit operation—while still keeping `a + 1 << 2` natural for computing bit offsets before shifting.

---

### Protocol Trait Mapping

The seven separated operator families map by leading character and postfix emptiness onto runtime protocols in `builtin.protocols.ops` and compile-time protocols in `meta.ops`:

| Lead Char | Postfix | Runtime Protocol | Comptime Protocol | Method Name |
|-----------|---------|------------------|-------------------|-------------|
| `+` | Any (default `""`) | `builtin.Add<.Rhs = R, .postfix = P>` | `meta.ComptimeAdd<.Rhs = R, .postfix = P>` | `add` |
| `-` | Any (default `""`) | `builtin.Sub<.Rhs = R, .postfix = P>` | `meta.ComptimeSub<.Rhs = R, .postfix = P>` | `sub` |
| `*` | Any (default `""`) | `builtin.Mul<.Rhs = R, .postfix = P>` | `meta.ComptimeMul<.Rhs = R, .postfix = P>` | `mul` |
| `/` | Any (default `""`) | `builtin.Div<.Rhs = R, .postfix = P>` | `meta.ComptimeDiv<.Rhs = R, .postfix = P>` | `div` |
| `%` | Any (default `""`) | `builtin.Rem<.Rhs = R, .postfix = P>` | `meta.ComptimeRem<.Rhs = R, .postfix = P>` | `rem` |
| `<` | Empty (`""`) | `builtin.Ord` | `meta.ComptimeOrd` | `lt` |
| `>` | Empty (`""`) | `builtin.Ord` | `meta.ComptimeOrd` | `gt` |
| `<` | Non-empty `P` | `builtin.Lt<.Rhs = R, .postfix = P>` | `meta.ComptimeLt<.Rhs = R, .postfix = P>` | `lt` |
| `>` | Non-empty `P` | `builtin.Gt<.Rhs = R, .postfix = P>` | `meta.ComptimeGt<.Rhs = R, .postfix = P>` | `gt` |

#### Runtime Protocol Declarations (`builtin.protocols.ops`)

```flurry
-- builtin.protocols.ops
pub trait Add where .Rhs: Type = Self, .postfix: str = "" {
    assoc Output: Type;

    fn add(self, rhs: Rhs) -> Output;
}
-- Sub, Mul, Div, and Rem have the identical shape

pub trait Lt where .Rhs: Type = Self, postfix: str {
    assoc Output: Type;

    fn lt(self, rhs: Rhs) -> Output;
}

pub trait Gt where .Rhs: Type = Self, postfix: str {
    assoc Output: Type;

    fn gt(self, rhs: Rhs) -> Output;
}
```

#### Compile-Time Protocol Declarations (`meta.ops`)

Compile-time operator protocols use `pure comptime trait` (see [Two-Phase Traits](../comptime/the-comptime-phases-of-traits.md)):

```flurry
-- meta.ops
pub pure comptime trait ComptimeAdd where .Rhs: Type = Self, .postfix: str = "" {
    assoc Output: Type;

    pure comptime fn add(self, rhs: Rhs) -> Output;
}
-- ComptimeSub, ComptimeMul, ComptimeDiv, and ComptimeRem have the identical shape

pub pure comptime trait ComptimeLt where .Rhs: Type = Self, postfix: str {
    assoc Output: Type;

    pure comptime fn lt(self, rhs: Rhs) -> Output;
}

pub pure comptime trait ComptimeGt where .Rhs: Type = Self, postfix: str {
    assoc Output: Type;

    pure comptime fn gt(self, rhs: Rhs) -> Output;
}
```

#### Protocol Boundaries and Design Invariants

1. **Unification of `Concat`:** Standalone `builtin.Concat` and `meta.ComptimeConcat` traits are removed; all value concatenation uses `Add<..., .postfix = "+">` and `ComptimeAdd<..., .postfix = "+">`. Pattern-matching protocols (`ConcatPatternView` and `StableConcatPatternView`) serve a distinct structural role and remain intact.
2. **Division between `Ord` and `Lt` / `Gt`:**
   - Empty-postfix `<` and `>` (as well as `<=` and `>=`) continue to dispatch through `Ord` / `ComptimeOrd`, preserving `*self` borrowed comparison and `bool` return contracts.
   - `Lt` / `Gt` (and `ComptimeLt` / `ComptimeGt`) are dedicated exclusively to **non-empty** postfixes. Their `postfix: str` clause parameter has **no empty-string default**, and they never intercept empty-postfix `<` or `>`.
3. **Coherence and trait identity:** `.postfix` is an ordinary compile-time `str` parameter participating fully in trait instance identity and coherence checking. Distinct `.postfix` strings denote distinct trait instances, so a single type may implement `Add` (default `""`), `Add<.postfix = "%">`, `Add<.postfix = "|">`, and `Add<.postfix = "+">` simultaneously without conflict.
4. **Evaluation order and contracts:** Left and right operands are evaluated **strictly left-to-right, once each**, before invoking the selected trait method. The method's purity, error row, effect row, stage, and affine move (`Once`) contracts apply identically to an explicit method call.

#### Complete Two-Phase Operator Trait Reference

For quick lookup across `builtin.protocols.ops` and `meta.ops`, all seven families follow two uniform signatures—additive/multiplicative (`Add`, `Sub`, `Mul`, `Div`, `Rem` with default `.postfix = ""`) and non-empty-postfix angle operators (`Lt`, `Gt` with required `postfix: str`):

| Operator Token | Runtime Trait & Arguments | Comptime Trait & Arguments |
|----------------|---------------------------|----------------------------|
| `a + b` | `builtin.Add<.Rhs = B, .postfix = "">` | `meta.ComptimeAdd<.Rhs = B, .postfix = "">` |
| `a +% b` | `builtin.Add<.Rhs = B, .postfix = "%">` | `meta.ComptimeAdd<.Rhs = B, .postfix = "%">` |
| `a +\| b` | `builtin.Add<.Rhs = B, .postfix = "\|">` | `meta.ComptimeAdd<.Rhs = B, .postfix = "\|">` |
| `a +. b` | `builtin.Add<.Rhs = B, .postfix = ".">` | `meta.ComptimeAdd<.Rhs = B, .postfix = ".">` |
| `a ++ b` | `builtin.Add<.Rhs = B, .postfix = "+">` | `meta.ComptimeAdd<.Rhs = B, .postfix = "+">` |
| `a - b` | `builtin.Sub<.Rhs = B, .postfix = "">` | `meta.ComptimeSub<.Rhs = B, .postfix = "">` |
| `a -% b` | `builtin.Sub<.Rhs = B, .postfix = "%">` | `meta.ComptimeSub<.Rhs = B, .postfix = "%">` |
| `a -\| b` | `builtin.Sub<.Rhs = B, .postfix = "\|">` | `meta.ComptimeSub<.Rhs = B, .postfix = "\|">` |
| `a * b` | `builtin.Mul<.Rhs = B, .postfix = "">` | `meta.ComptimeMul<.Rhs = B, .postfix = "">` |
| `a *% b` | `builtin.Mul<.Rhs = B, .postfix = "%">` | `meta.ComptimeMul<.Rhs = B, .postfix = "%">` |
| `a *\| b` | `builtin.Mul<.Rhs = B, .postfix = "\|">` | `meta.ComptimeMul<.Rhs = B, .postfix = "\|">` |
| `a / b` | `builtin.Div<.Rhs = B, .postfix = "">` | `meta.ComptimeDiv<.Rhs = B, .postfix = "">` |
| `a /% b` | `builtin.Div<.Rhs = B, .postfix = "%">` | `meta.ComptimeDiv<.Rhs = B, .postfix = "%">` |
| `a /\| b` | `builtin.Div<.Rhs = B, .postfix = "\|">` | `meta.ComptimeDiv<.Rhs = B, .postfix = "\|">` |
| `a % b` | `builtin.Rem<.Rhs = B, .postfix = "">` | `meta.ComptimeRem<.Rhs = B, .postfix = "">` |
| `a < b` | `builtin.Ord` (`lt(*self, rhs: *Self) -> bool`) | `meta.ComptimeOrd` (`lt(self, rhs: Self) -> bool`) |
| `a > b` | `builtin.Ord` (`gt(*self, rhs: *Self) -> bool`) | `meta.ComptimeOrd` (`gt(self, rhs: Self) -> bool`) |
| `a << n` | `builtin.Lt<.Rhs = N, .postfix = "<">` | `meta.ComptimeLt<.Rhs = N, .postfix = "<">` |
| `a <<< n` | `builtin.Lt<.Rhs = N, .postfix = "<<">` | `meta.ComptimeLt<.Rhs = N, .postfix = "<<">` |
| `a >> n` | `builtin.Gt<.Rhs = N, .postfix = ">">` | `meta.ComptimeGt<.Rhs = N, .postfix = ">">` |
| `a >>> n` | `builtin.Gt<.Rhs = N, .postfix = ">>">` | `meta.ComptimeGt<.Rhs = N, .postfix = ">>">` |

#### Left-to-Right Operand Evaluation and Affine Moves

Because operator invocations desugar directly to trait method calls taking `self` and `rhs` by value (except `Ord`, which borrows `*self` and `*rhs`):

- In `f() +% g()`, `f()` always completes (including any side effects, errors, or early exits) **before** `g()` begins evaluating.
- If `f()` propagates an error (`!`) or returns early, `g()` never runs.
- If `a` is an affine (non-`Copy`) type implementing `Add<.postfix = "+">`, `a ++ b` moves `a` and `b` into `add(a, b)` according to standard `Once` semantics; subsequent reads of `a` or `b` are statically rejected unless the type is `Copy`.

---

### Standard Postfix Conventions and Built-in Semantics

The built-in packages and standard library establish uniform conventions for standard postfixes:

| Postfix | Meaning | Representative Operators | Protocol Instance |
|---------|---------|--------------------------|-------------------|
| `""` | Standard arithmetic / ordering | `+`, `-`, `*`, `/`, `%`, `<`, `>` | `Add`/`Sub`/`Mul`/`Div`/`Rem` (default `.postfix = ""`); `Ord` |
| `%` | Wrapping (modular) arithmetic | `+%`, `-%`, `*%`, `/%` | `Add`/`Sub`/`Mul`/`Div` with `.postfix = "%"` |
| `\|` | Saturating arithmetic | `+\|`, `-\|`, `*\|`, `/\|` | `Add`/`Sub`/`Mul`/`Div` with `.postfix = "\|"` |
| `.` | Broadcast arithmetic | `+.`, `-.`, `*.`, `/.`, `%.` (and `<.`, `>.`) | Corresponding base protocol with `.postfix = "."` |
| `+` | Concatenation | `++` | `Add<.postfix = "+">` / `ComptimeAdd<.postfix = "+">` |
| `<` | Standard left shift | `<<` | `Lt<.Rhs = u32, .postfix = "<">` |
| `>` | Standard right shift | `>>` | `Gt<.Rhs = u32, .postfix = ">">` |
| `<<` | Cyclic rotate left | `<<<` | `Lt<.Rhs = u32, .postfix = "<<">` |
| `>>` | Cyclic rotate right | `>>>` | `Gt<.Rhs = u32, .postfix = ">>">` |

#### Built-in Behavioral Contracts

1. **Wrapping arithmetic (`%`):**
   - Implemented for all built-in fixed-width integers (`i8`..`i128`, `u8`..`u128`, `isize`, `usize`) across `Add`, `Sub`, `Mul`, and `Div` with `.postfix = "%"`.
   - `+%`, `-%`, and `*%` compute two's-complement / unsigned arithmetic modulo `2^W` and never abort on overflow.
   - `/%` still triggers a division-by-zero error when the divisor is `0`; for signed integers, `MIN /% -1` wraps to `MIN` instead of aborting on overflow.
2. **Saturating arithmetic (`|`):**
   - Implemented for all built-in fixed-width integers across `Add`, `Sub`, `Mul`, and `Div` with `.postfix = "|"`.
   - `+|`, `-|`, and `*|` clamp out-of-range results to the target type's `MAX` or `MIN`.
   - `/|` still triggers a division-by-zero error when the divisor is `0`; for signed integers, `MIN /| -1` saturates to `MAX`.
3. **Broadcast arithmetic (`.`):**
   - `.` is the standard suffix convention for element-wise broadcasting across multidimensional tensors, arrays, SIMD vectors, and compatible shapes or scalars (e.g., `matrix +. vec`, `xs *. 2.0`).
   - Individual container types implement `.postfix = "."` according to their own shape and dimensionality contracts; scalar types are not required to implement vacuous broadcast variants.
4. **Concatenation (`++`):**
   - Expressed uniformly through `Add<.postfix = "+">` and `ComptimeAdd<.postfix = "+">`:
     - `BitVec<W1> ++ BitVec<W2> -> BitVec<W1 + W2>` (most-significant bits on the left, least-significant bits on the right);
     - Standard library text and container concatenation (e.g., `String ++ str`);
     - Compile-time `str ++ str -> str` and `List<T> ++ List<T> -> List<T>` (via `ComptimeAdd<.postfix = "+">`).
5. **Shifts and cyclic rotations (`<<`, `>>`, `<<<`, `>>>`):**
   - Implemented for all built-in fixed-width integers and `BitVec<W>` via `Lt` / `Gt` with `Rhs = u32` and `Output = Self`:
     - `x << n` (`Lt<.Rhs = u32, .postfix = "<">`): standard left shift filling low bits with `0`. If `n >= bit_width(Self)`, triggers a checked failure (runtime panic; compile-time error in `comptime`).
     - `x >> n` (`Gt<.Rhs = u32, .postfix = ">">`): standard right shift—**arithmetic right shift** (sign-extending) for signed integers, and **logical right shift** (zero-filling high bits) for unsigned integers and `BitVec<W>`. If `n >= bit_width(Self)`, triggers a checked failure.
     - `x <<< n` (`Lt<.Rhs = u32, .postfix = "<<">`): cyclic rotate left (equivalent to `rotate_left(n)`). Shift distance is taken modulo `bit_width(Self)` and never fails for `n >= bit_width(Self)`.
     - `x >>> n` (`Gt<.Rhs = u32, .postfix = ">>">`): cyclic rotate right (equivalent to `rotate_right(n)`). Shift distance is taken modulo `bit_width(Self)` and never fails for `n >= bit_width(Self)`.
   - For non-cyclic shifts whose shift distance is masked modulo bit width, use explicit methods `wrapping_shl` / `wrapping_shr` or functions in `math`.
6. **User-defined postfixes:**
   - User code and third-party libraries may implement any lexically valid postfix (such as `+.`, `*^`, `+#`, `<>`) for custom types, provided the postfix consists of `1..=4` characters from `<>-+/*%^&!#.|` and the full token is neither `--` nor `->`.
   - Standard orphan rules and coherence rules apply identically to ordinary trait implementations.

#### Edge-Case Behavior Matrix for Built-In Fixed-Width Integers

The matrix below summarizes exact boundary behavior across standard, wrapping (`%`), saturating (`|`), shift (`<<` / `>>`), and rotate (`<<<` / `>>>`) operators on fixed-width signed (`iW`) and unsigned (`uW`) integers of bit width `W`:

| Operation | Unsigned Overflow / Underflow | Signed Overflow (`MAX + 1`, `MIN - 1`, etc.) | Signed `MIN / -1` | Division by `0` | Shift Distance `n >= W` |
|-----------|-------------------------------|----------------------------------------------|-------------------|-----------------|-------------------------|
| `+`, `-`, `*`, `/` | Checked failure | Checked failure | Checked failure | Division-by-zero error | N/A |
| `+%`, `-%`, `*%` | Wraps mod `2^W` | Two's-complement wrap mod `2^W` | N/A | N/A | N/A |
| `/%` | N/A (cannot overflow) | N/A | Wraps to `MIN` | Division-by-zero error | N/A |
| `+\|`, `-\|`, `*\|` | Clamps to `0` or `uW.MAX` | Clamps to `iW.MIN` or `iW.MAX` | N/A | N/A | N/A |
| `/\|` | N/A | N/A | Saturates to `iW.MAX` | Division-by-zero error | N/A |
| `<<` | Discards high bits, zero-fills low bits | Discards high bits, zero-fills low bits | N/A | N/A | **Panic** (runtime) / **Compile error** (`comptime`) |
| `>>` | Logical right shift (zero-fill high bits) | Arithmetic right shift (sign-extend) | N/A | N/A | **Panic** (runtime) / **Compile error** (`comptime`) |
| `<<<` | Cyclic rotate left by `n mod W` | Cyclic rotate left by `n mod W` | N/A | N/A | Valid (reduces `n mod W`) |
| `>>>` | Cyclic rotate right by `n mod W` | Cyclic rotate right by `n mod W` | N/A | N/A | Valid (reduces `n mod W`) |

#### Step-by-Step Elaboration Walkthrough

Consider evaluating `let r = x +% y;` where `x: u8` and `y: u8`:

1. **Lexing:** Because `+%` is flanked by whitespace, the lexer emits `SeparatedPlus("%")`.
2. **Parsing:** Leading `+` places the expression at precedence `60`, left-associative.
3. **Protocol lookup:** The elaborator retrieves the declaration identity of `builtin.Add` (in runtime context) or `meta.ComptimeAdd` (in compile-time context) from `language-items.conf`.
4. **Trait instantiation:** It forms the obligation `u8 :- Add<.Rhs = u8, .postfix = "%">` and resolves the unique implementation in `builtin`.
5. **Associated type & call check:** `Add.Output` resolves to `u8`. Left operand `x` evaluates before right operand `y`, each once, respecting purity, move, and error/effect contracts.
6. **Codegen:** Because resolution confirmed the standard built-in `u8` implementation, the backend lowers directly to an LLVM wrapping `add i8` instruction while erasing `.postfix = "%"` completely.

Now consider `let mask = flags << shift;` where `flags: u32` and `shift: u32`:
1. `<<` lexes as `SeparatedLt("<")` and parses at precedence `55` (tighter than `==` at `40`, looser than `+` at `60`).
2. Because the postfix `"<"` is non-empty, elaboration targets `builtin.Lt<.Rhs = u32, .postfix = "<">` (never `Ord`).
3. Codegen emits a deterministic bounds check `shift < 32` (panicking if violated) unless static range analysis proves `shift < 32`, and then executes `shl i32`.

---

## Common Examples

### Wrapping, Saturating, Shifts, and Generic Constraints

```flurry
fn arith_demo(a: u8, b: u8, shift: u32) -> Tuple<u8, u8, u8, u8> {
    let wrapped = a +% b;
    let clamped = a +| b;
    let shifted = a << shift;
    let rotated = a <<< 3u32;
    (wrapped, clamped, shifted, rotated)
}

fn generic_sat_add(x: T, y: T) -> T
where
    T :- Add<.Rhs = T, .postfix = "|">,
    requires T.as(Add<.Rhs = T, .postfix = "|">).Output == T,
{
    x +| y
}
```

Because built-in fixed-width integers implement `Add<.Rhs = Self, .postfix = "|">`, calling `generic_sat_add(200u8, 100u8)` satisfies the generic constraints directly and returns `255u8`.

### Concatenation and Custom Postfixes (Broadcast Arithmetic)

```flurry
struct Vec2 {
    x: f64,
    y: f64,
}

-- Scalar broadcast addition: v +. s
impl Add<.Rhs = f64, .postfix = "."> for Vec2 {
    assoc Output: Type = Vec2;

    fn add(self, rhs: f64) -> Vec2 {
        Vec2 { x: self.x + rhs, y: self.y + rhs }
    }
}

comptime fn greeting(name: str) -> str {
    "hello, " ++ name
}
```

### Precedence Between Shifts, Arithmetic, and Comparisons

```flurry
fn bit_mask_matches(flags: u32, bit: u32) -> bool {
    -- Non-empty-postfix < / > has precedence 55: higher than == (40), lower than + (60)
    -- Parses unambiguously as: flags == (1u32 << (bit + 1u32))
    flags == 1u32 << bit + 1u32
}
```

### Boundary and Rejected Forms

```flurry
-- Rejected: wrapping compound assignment does not exist
-- x +%= 1u32;

-- Valid: explicit wrapping assignment
var x: u32 = 42u32;
x = x +% 1u32;

-- Rejected: missing whitespace around infix operator
-- let bad = a+%b;

-- Rejected: postfix length > 4 characters (total > 5)
-- let too_long = a +%%%%% b;

-- Rejected: '=' is not in the postfix alphabet
-- let bad_eq = a +=+ b;

-- Rejected: '--' always starts a line comment, not a custom '-' postfix
-- let commented = a -- b;
```

### Custom Domain Postfix Example (Matrix / Vector Algebra)

Libraries can define domain-specific operator families cleanly without colliding with standard arithmetic or introducing global precedence surprises:

```flurry
struct Mat2 {
    m00: f64, m01: f64,
    m10: f64, m11: f64,
}

-- Element-wise Hadamard product using custom postfix "*."
impl Mul<.Rhs = Mat2, .postfix = "."> for Mat2 {
    assoc Output: Type = Mat2;

    fn mul(self, rhs: Mat2) -> Mat2 {
        Mat2 {
            m00: self.m00 * rhs.m00,
            m01: self.m01 * rhs.m01,
            m10: self.m10 * rhs.m10,
            m11: self.m11 * rhs.m11,
        }
    }
}

-- Standard matrix product (`*`, default `.postfix = ""`) coexists without conflict
impl Mul for Mat2 {
    assoc Output: Type = Mat2;

    fn mul(self, rhs: Mat2) -> Mat2 {
        Mat2 {
            m00: self.m00 * rhs.m00 + self.m01 * rhs.m10,
            m01: self.m00 * rhs.m01 + self.m01 * rhs.m11,
            m10: self.m10 * rhs.m00 + self.m11 * rhs.m10,
            m11: self.m10 * rhs.m01 + self.m11 * rhs.m11,
        }
    }
}
```

Because `Mul<.Rhs = Mat2, .postfix = ".">` and `Mul<.Rhs = Mat2, .postfix = "">` are distinct trait instances, both `a * b` and `a *. b` type-check cleanly at multiplicative precedence `70`, obey coherence, and work uniformly in generic functions constrained by `T :- Mul<.postfix = ".">`.

---

## Key Differences from Rust, Zig, C, and C++

| Language | Counterpart and Key Differences |
|----------|---------------------------------|
| **Rust** | Arithmetic variants are expressed via methods (`wrapping_add`, `saturating_add`, `rotate_left`) or wrapper types (`Wrapping<T>`, `Saturating<T>`) without a general postfix operator protocol; shifts use standalone `Shl` / `Shr` traits. ([Rust operators](https://doc.rust-lang.org/reference/expressions/operator-expr.html)) |
| **Zig** | Provides built-in `+%`, `-%`, `*%` (wrapping) and `+\|`, `-\|`, `*\|` (saturating) as fixed lexical operators that cannot be overloaded for user types and are not backed by a parameterized postfix trait system. ([Zig operators](https://ziglang.org/documentation/master/#Operators)) |
| **C / C++** | C++ allows overloading a fixed set of built-in operators without extensible postfix combinations and lacks built-in saturating arithmetic or rotate operators; C has no operator overloading. ([C++ operator overloading](https://eel.is/c++draft/over.oper)) |

---

## Runtime Implementation Guidance

1. **Direct lowering fast paths:** While built-in fixed-width integers and `BitVec` provide complete trait implementations for wrapping, saturating, shift, rotate, and concatenation operators, backends may lower confirmed calls directly to target LLVM instructions or intrinsics (`add`, `uadd.sat`, `sadd.sat`, `shl`, `lshr`, `ashr`, `fshl`, `fshr`, etc.). Every fast path **must** preserve the exact overflow, division-by-zero, and shift-out-of-range semantics of the corresponding `builtin` implementation.
2. **Zero runtime overhead for `.postfix`:** `.postfix` is purely a compile-time parameter and is completely erased before runtime code generation; it never introduces runtime string comparisons or dynamic dispatch.
3. **Deterministic shift bounds checking:** Standard `<<` and `>>` must perform deterministic bounds checking when `n >= bit_width` and panic rather than emitting undefined/poison LLVM shift values. Bounds checks may be elided only when `n < bit_width` is statically proven.

### Backend Fast-Path Lowering Mapping (Built-In Integers & `BitVec`)

Once trait resolution confirms that an operator resolves to the standard `builtin` implementation for a fixed-width integer or `BitVec<W>`, the LLVM backend may emit the following target instructions directly while maintaining 100% behavioral equivalence:

| Operator | Confirmed Built-In Receiver | Target LLVM Lowering | Required Runtime Checks |
|----------|-----------------------------|----------------------|-------------------------|
| `+%`, `-%`, `*%` | `iW`, `uW`, `isize`, `usize` | `add`, `sub`, `mul` (no `nsw`/`nuw`) | None (wraps mod `2^W`) |
| `/%` | `uW`, `usize` | `udiv` | Divisor `!= 0` |
| `/%` | `iW`, `isize` | Guard `MIN / -1 => MIN`, else `sdiv` | Divisor `!= 0` |
| `+\|`, `-\|` | `uW`, `usize` | `llvm.uadd.sat.*`, `llvm.usub.sat.*` | None |
| `+\|`, `-\|` | `iW`, `isize` | `llvm.sadd.sat.*`, `llvm.ssub.sat.*` | None |
| `*\|` | `iW`, `uW`, `isize`, `usize` | Overflow-checked multiply + clamp to `MIN`/`MAX` | None (clamps) |
| `/\|` | `iW`, `isize` | Guard `MIN / -1 => MAX`, else `sdiv` | Divisor `!= 0` |
| `<<` | `iW`, `uW`, `isize`, `usize`, `BitVec<W>` | `shl` | `n < bit_width(Self)` (panic if violated; elide if statically proven) |
| `>>` | `uW`, `usize`, `BitVec<W>` | `lshr` | `n < bit_width(Self)` (panic if violated; elide if statically proven) |
| `>>` | `iW`, `isize` | `ashr` | `n < bit_width(Self)` (panic if violated; elide if statically proven) |
| `<<<` | `iW`, `uW`, `isize`, `usize`, `BitVec<W>` | `llvm.fshl.*(x, x, n)` (or mod-`W` rotate for non-power-of-2 `BitVec`) | None (reduces `n mod W`) |
| `>>>` | `iW`, `uW`, `isize`, `usize`, `BitVec<W>` | `llvm.fshr.*(x, x, n)` (or mod-`W` rotate for non-power-of-2 `BitVec`) | None (reduces `n mod W`) |
| `++` | `BitVec<W1>`, `BitVec<W2>` | Zero-extend + shift + OR into `BitVec<W1 + W2>` | None |

### Generic and Comptime Equivalence Requirement

Whether an operator is invoked concretely (`200u8 +| 100u8`), polymorphically through a generic trait bound (`T :- Add<.Rhs = T, .postfix = "|">`), or inside a `comptime fn` (`ComptimeAdd<.postfix = "|">`), the observable result and failure conditions must match identically:

```flurry
comptime fn comptime_clamp() -> u8 {
    200u8 +| 100u8 -- evaluates to 255u8 at compile time
}

fn runtime_clamp(a: u8, b: u8) -> u8 {
    a +| b         -- evaluates to 255u8 for (200u8, 100u8) at runtime
}

test {
    assumes comptime_clamp() == runtime_clamp(200u8, 100u8);
}
```

Any discrepancy between a backend fast path, a `builtin` method body, and the `comptime` evaluator is a compiler bug.

---

## Compiler Implementation Guidance

1. **Lexer (`lex`):**
   - Represent the 7 separated operator tokens with a compact postfix payload (`0..=4` ASCII bytes), replacing standalone legacy tokens (`PlusPercent`, `MinusPercent`, `StarPercent`, `SlashPercent`, `PlusPlus`) and removing `PlusPercentEq`, `MinusPercentEq`, `StarPercentEq`, and `SlashPercentEq`.
   - When scanning an operator starting with `<`, `>`, `+`, `-`, `*`, `/`, or `%` immediately preceded by whitespace: first check for `--` (line comment) and exact `->` (`Arrow`); next scan up to 4 contiguous characters from `<>-+/*%^&!#.|`; if immediately followed by whitespace, emit the corresponding separated operator token with its postfix payload; otherwise backtrack and tokenize via non-separated token rules.
2. **Parser (`parse`):**
   - Look up Pratt precedence by leading character and postfix emptiness: empty-postfix `<` / `>` = `40`, non-empty-postfix `<` / `>` = `55`, `+` / `-` (any postfix) = `60`, `*` / `/` / `%` (any postfix) = `70`.
   - Parse `ConcatPattern` in pattern position by matching `SeparatedPlus` with postfix `"+"`.
   - Inside CMTT contextual pattern types `< S -| ... >`, recognize `SeparatedMinus("|")` and `SeparatedMinus("|>")` as the `-|` separator (with the latter's trailing `>` closing `< ... >`).
3. **Elaboration and type checking:**
   - Lower every suffixed binary operator uniformly into a general protocol query: look up the declaration identity of `Add` / `Sub` / `Mul` / `Div` / `Rem` / `Lt` / `Gt` (and their `comptime` counterparts) via `language-items.conf`, substitute `.postfix = <literal str>` and the operand types, and perform standard trait resolution and substitution. Empty-postfix `<` / `>` continue through `Ord` / `ComptimeOrd`.
   - Do **not** hardcode type-checker shortcuts that bypass trait identity for `++`, `+%`, `+|`, `<<`, or any other suffix. Lowering fast paths for built-in numeric types may activate only after trait resolution confirms the standard built-in implementation, guaranteeing identical semantics in both concrete and generic contexts.
4. **Diagnostics and coherence checks:**
   - When no implementation exists for a given `(Self, Rhs, .postfix)` triple, diagnostics should display the exact operator spelling alongside the queried trait instance (for example, `u8 does not implement Add<.Rhs = u8, .postfix = "^">`) so users immediately see whether the mismatch stems from operand types or an unimplemented postfix.
   - When an infix operator fails whitespace rules (such as `a+b` or `a+%b`), parser diagnostics should point clearly to the missing whitespace boundary around the separated operator rather than reporting a misleading cascade of unexpected-token errors.
   - When a user attempts to implement `Lt` or `Gt` with `.postfix = ""`, reject or keep empty-postfix `<` / `>` routed strictly through `Ord` / `ComptimeOrd` so ordering semantics remain coherent across the entire program.
   - During incremental compilation, `.postfix` string literals participate directly in trait-instance identity keys, ensuring that adding a new postfix implementation (e.g., `Add<.postfix = "."> for Vec2`) never invalidates callers using unrelated postfixes (e.g., `Add<.postfix = ""> for Vec2`).

### Summary Checklist for Library Authors Adding Custom Postfixes

When introducing a custom suffixed operator in a library package:

1. **Choose a semantically clear leading character** matching the desired precedence tier (`55` for `<`/`>`, `60` for `+`/`-`, `70` for `*`/`/`/`%`).
2. **Pick a 1–4 character postfix** from `<>-+/*%^&!#.|` that avoids `--`, `->`, and established built-in conventions (`%` wrapping, `|` saturating, `.` broadcast, `+` concat, `<`/`>` shift, `<<`/`>>` rotate) unless implementing that convention.
3. **Respect orphan and coherence rules:** Implement the operator trait in the package defining the receiver type (or associated local type) so downstream packages never observe conflicting implementations.
4. **Provide matching `meta.Comptime*` implementations** whenever the type is also intended for compile-time computation in `U₁`.
5. **Document overflow, error, and purity contracts** explicitly on the implementation so callers can rely on the operator inside `pure` functions and pattern guards.

### Generic Bounds Over Suffixed Operators

Because `.postfix` is an ordinary compile-time `str` parameter on `Add`, `Sub`, `Mul`, `Div`, `Rem`, `Lt`, and `Gt`, generic algorithms can abstract directly over wrapping, saturating, broadcast, concatenation, or shift operations without special language syntax:

```flurry
-- Generic cyclic rotate-left helper valid for any built-in integer or BitVec<W>
fn rotl_twice(x: T, shift: u32) -> T
where
    T :- Lt<.Rhs = u32, .postfix = "<<">,
    requires T.as(Lt<.Rhs = u32, .postfix = "<<">).Output == T,
{
    (x <<< shift) <<< shift
}

-- Generic concatenation helper valid for BitVec, String, or any custom Add<.postfix = "+">
fn concat_three(a: T, b: T, c: T) -> T
where
    T :- Add<.Rhs = T, .postfix = "+">,
    requires T.as(Add<.Rhs = T, .postfix = "+">).Output == T,
{
    a ++ b ++ c
}
```

At definition-site normalization, PTC checks each constraint directly against the operator's trait signature and associated `Output` type, catching missing bounds before any caller instantiates the function.
