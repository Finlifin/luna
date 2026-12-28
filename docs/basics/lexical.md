# Lexical Structure

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/basics/lexical.md)

Flurry source files are UTF-8 text streams decomposed into a sequence of **tokens** by the lexer before parsing. Flurry's lexical rules are designed to keep common systems-programming constructs—such as nested generic type arguments, unary minus, pointer prefixes, infix arithmetic, and operator suffixes—unambiguous at the token level without context-sensitive parser hacks.

---

## Identifiers

Identifiers name variables, constants, functions, parameters, types, traits, modules, packages, labels, and fields.

### Lexical Rules

- Must begin with an ASCII **letter** (`a`–`z`, `A`–`Z`) or an **underscore** (`_`).
- Subsequent characters may be any number of ASCII letters (`a`–`z`, `A`–`Z`), digits (`0`–`9`), or underscores (`_`).
- Identifiers are **case-sensitive**: `myVar` and `myvar` denote distinct names, as do `self` and `Self`, or `itself` and `Itself`.
- A standalone underscore `_` is **not** an ordinary identifier; it is wildcard punctuation whose meaning depends on the surrounding expression, pattern, or parameter position (see [Unit, `null`, Wildcard, and `undefined`](./unit-null-undefined.md)).

```flurry
let user_name = "Alice";
const MAX_CONNECTIONS = 100;
fn _internal_helper() {
    let counter_2 = 0u32;
}
```

```flurry
-- Rejected: identifiers cannot begin with a digit
-- let 2nd_item = 10;
```

For recommended capitalization and word-choice conventions across declarations, error types, and enum variants, see [Grammar Style: Naming Conventions](../grammar/index.md#naming-conventions).

---

## Keywords and Reserved Words

Keywords carry fixed syntactic roles in specific grammar positions and cannot be used as unescaped names in ordinary binding positions. Case is significant (`self` and `Self` are distinct keywords). The table below lists the complete spelling set of active language keywords; punctuation and operator symbols are excluded.

### Active Keywords

| Category | Keywords |
|----------|----------|
| **Definitions & Organization** | `assoc`, `case`, `const`, `define`, `derive`, `effect`, `enum`, `fn`, `impl`, `mod`, `newtype`, `private`, `pub`, `struct`, `template`, `test`, `trait`, `typealias`, `union`, `use` |
| **Bindings & Parameters** | `catch`, `implicit`, `itself`, `Itself`, `lambda`, `let`, `quote`, `self`, `Self`, `var` |
| **Control Flow & Patterns** | `as`, `async`, `await`, `break`, `continue`, `do`, `else`, `error`, `for`, `handles`, `if`, `in`, `is`, `match`, `matches`, `ref`, `resume`, `return`, `when`, `while` |
| **Stages & Checking Modes** | `atomic`, `comptime`, `defer`, `inline`, `pure`, `spec`, `unsafe`, `verified` |
| **Types & Specifications** | `asserts`, `assumes`, `decreases`, `dyn`, `ensures`, `exists`, `forall`, `invariant`, `lift`, `outcomes`, `predicate`, `refines`, `requires`, `where` |
| **Logic & Fixed Values** | `and`, `false`, `not`, `null`, `or`, `true`, `undefined` |

### Positional Notes on Specific Keywords

Lexical recognition confirms only the keyword spelling; it does **not** permit arbitrary keywords to appear in every parameter or declaration slot:

- `template` introduces function templates, `quote` function templates, and test templates (see [Function and Test Templates](../functions/templates.md)).
- `quote` appears both in quotation expressions/functions and as a parameter role modifier for runtime-dependent or staged parameters (see [Parameter Stages and Clauses](../functions/comptime_fn.md)).
- `defer` preserves an expression at compile time without forcing premature evaluation.
- `var` and `Itself` obey the binding mutability rules and reflexive naming rules respectively.

### Reserved Words

The following spellings are reserved for dedicated language syntax. This lexical table reserves their tokens without granting them ad-hoc semantics outside their designated grammar productions:

```text
Fn  axiom  extend  ghost  lemma  opaque  opens  static
```

### Notable Non-Keywords

Several names that are commonly used in Flurry code are **ordinary identifiers**, not keywords:

1. **`default` and `move`:** Both are ordinary identifiers. They may be used freely as declaration names, parameter names, local bindings, member names, and import aliases, obeying standard lexical scoping, visibility, and shadowing rules:

   ```flurry
   mod values {
       pub fn default() -> u32 { 1u32 }
   }

   use values.default as move;

   fn read() -> u32 {
       let default = move();
       default
   }
   ```

2. **Built-in type and namespace names:** `Type`, `Any`, `any`, `u32`, `bool`, `char`, `void`, `NoReturn`, `attrs`, `builtin`, and `extern` do not automatically become keywords merely because they are ubiquitous or built-in.
   - Primitive names (`bool`, `char`, `void`, `NoReturn`, `u32`, etc.) are bound inside the built-in packages via `'builtin` and exported through `builtin.prelude`; they resolve through normal identifier and path lookup.
   - By contrast, `true` and `false` remain boolean literal keywords.
   - Function ABI selection uses typed attributes such as `^attrs.abi(.c)`; Flurry has **no `extern` modifier syntax**.
   - Standalone `_` is wildcard punctuation whose interpretation is determined by the surrounding expression, pattern, or parameter grammar.

---

## Whitespace-Sensitive Operators (`separated op`)

Flurry applies a **whitespace-sensitivity rule** to seven base binary operators at the lexical level. This eliminates classic systems-language ambiguities—especially between nested generic angle brackets (`<` / `>`), unary negation (`-`), pointer prefix (`*`), and binary arithmetic—while simultaneously providing a uniform, unambiguous foundation for **operator postfixes**.

### Lexical Specification

- **Seven base leading characters:** `<`, `>`, `+`, `-`, `*`, `/`, `%`.
- **Postfix payload:** After the base leading character, a separated operator may carry **`0` to `4` postfix characters** (for a total operator token length of **`1` to `5` characters**).
- **Allowed postfix alphabet (13 characters):**
  ```text
  <  >  -  +  /  *  %  ^  &  !  #  .  |
  ```
- **Whitespace boundary requirement:** The lexer recognizes a sequence as a separated operator carrying its postfix payload **if and only if** both the character immediately preceding the leading character and the character immediately following the final postfix character are whitespace (space, tab, newline, etc.). Whenever at least one side touches a non-whitespace character, the sequence is **not** a separated operator and is tokenized as adjacent non-separated tokens (for example, generic `<` / `>`, unary `-`, or pointer `*`).

### Lexical Priority Exceptions and Special Boundaries

1. **Line comment `--` and arrow `->`:**
   - `--` (and any sequence beginning with `--`) **always** begins a line comment, taking strict precedence over `separated op`.
   - `->` **always** lexes as the `Arrow` token, taking strict precedence over `separated op`.
2. **CMTT contextual pattern separator `-|`:**
   - Because `|` is part of the postfix character set, `-|` inside a CMTT contextual pattern type `< S -| x: T >` is disambiguated at the **parser** level within `< ... >` syntax bounds (whereas `a -| b` in expression position is saturating subtraction).
3. **Concatenation pattern `++`:**
   - In pattern matching, `ConcatPattern` (`p ++ q`) uses the same separated operator `++` and therefore requires whitespace on both sides.
4. **Compound assignment operators:**
   - Standard compound assignment retains `+=`, `-=`, `*=`, `/=`, and `%=` (note that `=` is intentionally outside the postfix character set, keeping compound assignments orthogonal to separated ops).
   - Wrapping compound assignment operators (`+%=`, `-%=`, `*%=`, `/%=`) are **not** part of the language; write `x = x +% y` explicitly.

### Examples: Separated vs. Tight Tokens

```flurry
let sum = a + b;                            -- empty-postfix binary addition
let wrapped = a +% b;                       -- wrapping addition (postfix "%")
let clamped = a +| b;                       -- saturating addition (postfix "|")
let shifted = a << 2u32;                    -- left shift (postfix "<")
let rotated = a >>> 1u32;                   -- rotate right (postfix ">>")
let neg = -23;                              -- '-' touches '23': unary minus
let ptr_ty: *u32 = val.ref;                 -- '*' touches 'u32': pointer prefix
let matrix: Array<Array<i32, 2>, 2> = ...;  -- '>>' touches '2': two closing angle brackets, not right shift
```

```flurry
-- Rejected as infix addition: missing whitespace around '+'
-- let bad = a+b;
-- Rejected as concatenation pattern: missing whitespace around '++'
-- seq match { head++tail => ... }
```

For the full postfix protocol, precedence hierarchy, and trait mappings, see [Operators and Suffix Protocols](./operators.md).

---

## Comments

Comments are treated as whitespace boundaries by the lexer and discarded before semantic analysis. Flurry provides two comment forms:

### Line Comments

A line comment starts with `--` and extends to the end of the current line (newline or end-of-file):

```flurry
-- Compute the maximum frame payload size
let timeout_ms = 1000; -- timeout in milliseconds
```

Because `--` always takes lexical precedence over separated operators, `a -- b` starts a comment at `--` rather than forming a binary operator.

### Nestable Block Comments

A block comment starts with `{-` and ends with `-}`. Block comments may span multiple lines and **support arbitrary nesting**, making it safe to comment out regions that already contain block comments:

```flurry
{-
  Outer block comment explaining the algorithm.
  {- Nested block comment: closes only the inner level -}
  Still inside the outer block comment.
-}
```

An unclosed `{-` (or unbalanced nested `{-` without a matching `-}`) is a lexical error.

---

## Semicolons and Statement Termination

Flurry uses semicolons (`;`) to separate consecutive statements within a block. To avoid redundant punctuation after block-structured statements, Flurry enforces one uniform elision rule:

> **When the final token of a statement is a closing brace `}`, the semicolon that would otherwise follow it is omitted; all other statements are separated by `;`.**

```flurry
struct Point { x: i32, y: i32 }   -- ends with '}': semicolon omitted

fn main() {
    println("Hello");             -- ends with ')': semicolon required
    if true {
        do_something();
    }                             -- 'if' statement ends with '}': semicolon omitted
    let label = code match {
        0 => "ok",
        _ => "err",
    }                             -- 'let ... match { ... }' ends with '}': semicolon omitted
    println(label);
}
```

### Summary of Separator Rules

| Construct Ending | Separator After Statement | Example |
|------------------|---------------------------|---------|
| Closing brace `}` | **Omitted** (do not write `};`) | `if cond { ... }`, `while cond { ... }`, `let x = v match { ... }` |
| Any other token (`)`, identifier, literal, `]`, etc.) | **Required** `;` before next statement | `let x = 1;`, `work();`, `return val;` |
| Final expression of a block (block result) | No trailing `;` | `{ let a = 1; a + 2 }` |

Note that general comma-separated lists (struct fields, function parameters, tuple elements, `match`/`when` arms) follow their own comma separator rules rather than statement semicolon rules. See [Grammar Style: Separators](../grammar/index.md#separators-attributes-and-semicolon-elision).

---

## Whitespace, Delimiters, and Punctuation Quick Reference

To assist lexer implementers and language readers, the table below summarizes how Flurry's non-alphanumeric punctuation tokens interact at the lexical boundary:

| Token / Form | Role | Lexical Notes |
|--------------|------|---------------|
| `-- ...` | Line comment | Always wins over `separated op`; extends to `\n` or EOF |
| `{- ... -}` | Block comment | Nestable; unclosed block comment is a lexical error |
| `->` | Arrow | Always wins over `separated op` |
| `=>` | Arm arrow | Separates pattern/condition from arm body in `match` and `when` |
| `:-` | Trait bound / satisfaction | Infix relation at comparison precedence |
| `==>` | Logical implication | Used in specifications and propositional constraints |
| `\|>` | Pipeline | Left-associative infix pipeline operator |
| `'` | Take-view / char delimiter | Postfix `expr'id` takes a view; `'c'` delimits a character literal |
| `^` | Typed attribute prefix | Introduces `^attrs.*` or user attribute expressions |
| `.` | Projection / symbol / config | `a.b` projects members; `.id` forms symbols or enum shorthand; `.id expr` writes definition configuration |
| `..`, `..=`, `...` | Range and rest/variadic | Half-open range, inclusive range, and variadic/rest spread |
| `+=`, `-=`, `*=`, `/=`, `%=` | Compound assignment | Base forms only; `=` is excluded from `separated op` postfixes |

### Whitespace Equivalence

Spaces (`U+0020`), horizontal tabs (`U+0009`), carriage returns (`U+000D`), line feeds (`U+000A`), and comments all satisfy the whitespace boundary required on both sides of a `separated op`. Consequently, breaking a long arithmetic or shift expression across lines—such as placing `+` or `<<` at the start or end of a line—continues to satisfy the surrounding whitespace requirement naturally:

```flurry
let total = first_term
    + second_term
    +% third_term;
```

However, removing whitespace on either side (`first_term+ second_term` or `first_term +second_term`) breaks the `separated op` boundary and is not tokenized as an infix operator.
