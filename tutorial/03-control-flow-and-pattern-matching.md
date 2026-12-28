# 03. Control Flow, Pattern Matching, and Jump Guards

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/03-control-flow-and-pattern-matching.md)

Flurry draws a clean line between **value-producing conditionals** (`if`, `when`, `match`) and **statement loops** (`while`, `for`). On top of those basics, four everyday idioms shape almost all real Flurry code: flat `when` expressions, postfix `expr match { ... }`, guarded early exits (`return ... while cond;`), and refutable pattern bindings (`if ... is ... do`, `while ... is ... do`, and `let ... else`).

In this chapter you will learn how to structure branching, loops, pattern matching, and early exits with minimal nesting.

## Conditional Expressions: `if` and `when`

`if` is an expression whose condition must have type `bool` (integers and pointers never coerce implicitly to `bool`). When `if` produces a value, all branches must unify to a compatible type; an `if` without `else` has type `void` (unless the taken branch statically diverges).

```flurry
fn abs_diff(a: i32, b: i32) -> i32 {
    if a >= b { a - b } else { b - a }
}

-- Compile-time error: branch types disagree (i32 vs str)
-- fn bad_if(flag: bool) -> i32 { if flag { 1 } else { "two" } }
```

When testing three or more independent boolean conditions, use **`when`**. Note that **`when` takes no scrutinee**—each arm evaluates its boolean predicate in source order, and the first `true` arm executes:

```flurry
fn http_category(code: u16) -> str {
    when {
        code >= 200u16 and code < 300u16 => "success",
        code >= 300u16 and code < 400u16 => "redirect",
        code >= 400u16 and code < 500u16 => "client_error",
        code >= 500u16 and code < 600u16 => "server_error",
        else => "other",
    }
}
```

## Postfix `match` and Core Patterns

Multi-arm pattern matching is written postfix as `expr match { ... }`, keeping dataflow left-to-right. Multi-arm `match` must be **exhaustive**: every possible value of the scrutinee must be covered (or caught by a `_` wildcard).

```flurry
enum Token {
    eof,
    number(i64),
    ident(str),
    punct(char),
}

fn describe_token(tok: Token) -> str {
    tok match {
        .eof => "end of input",
        .number(n) if n < 0 => "negative number",
        .number(0) => "zero",
        .number(_) => "positive number",
        .ident("if" or "when" or "match") => "control keyword",
        .ident(_) => "identifier",
        .punct('(' or ')') => "parenthesis",
        .punct(_) => "punctuation",
    }
}
```

Core pattern combinators compose recursively:

| Pattern Form | Syntax | Example |
|---|---|---|
| Literal / negative numeric | `0`, `-3`, `'a'`, `"ok"`, `true` | `-1 => "err"` |
| Binding / wildcard | `x`, `_` | `_ => "fallback"` |
| Range | `a..b`, `a..=b`, `..=b`, `a..` | `0..=9 => "digit"` |
| Alternative | `p1 or p2` | `' ' or '\t' or '\n' => true` |
| Whole binding | `pat as whole` | `{ ready: true } as whole => whole` |
| Guard | `pat if cond` | `n if n % 2 == 0 => "even"` |
| Tuple / struct / slice | `(a, b)`, `{ x, y: 0 }`, `[head, ...rest]` | `[first, ..._] => first` |
| Sequential computation | `pat and expr is pat2` | `n and (n % 2 == 0) is true => "even"` |

Note three important details on floating-point ranges, guards, and predicate matching:

- In IEEE 754 `f32`/`f64` matching, `NaN` fails every ordered range (`..0.0` and `0.0..` do not cover `NaN`), so include `_` (or a self-comparison guard `x if x != x`) for exhaustiveness.
- Pattern guards use **`if`** (`n if n > 0`), whereas jump guards on `return`/`break`/`continue` use **`while`**.
- The boolean predicate form `expr matches pat` evaluates to `bool` without exporting bindings. When using a struct pattern inside an `if` condition, wrap it in parentheses so the `{` is not parsed as the `if` body: `if (pt matches Point { x: 0, y: _ }) { ... }`.

## Loops, Labels, and Guarded Jumps

`while` and `for` are **statements**, not expressions, and `break` carries no value. Infinite loops are written `while true { ... }`.

- `for pat in iterable { ... }` iterates over ranges (`0usize..n`, `0usize..=n`), slices, arrays, and any type implementing `Iterator` or `IntoIterator`.
- Attach a label to any loop with `:name` (`for :outer ...` or `while :scan ...`) and target it with `break outer;` or `continue outer;`.

### High-Frequency Idiom: `return` / `break` / `continue ... while cond;`

To avoid one-line `if` pyramids around early exits, append **`while cond`** directly to `return`, `break`, or `continue`. The jump runs only when `cond` evaluates to `true`:

```flurry
fn find_in_matrix(rows: Slice<Slice<i32>>, target: i32) -> ?Tuple<usize, usize> {
    for :row r in 0usize..rows.len() {
        let line? = rows.get(r) else { continue row; }
        for :col c in 0usize..line.len() {
            let cell? = line.get(c) else { break col; }
            continue col while cell < 0;           -- skip negative entries
            break row while cell == -999;          -- sentinel stops search
            return (r, c) while cell == target;    -- found target
        }
    }
    null
}
```

Using `while` (never `if`) for exit guards keeps syntax unambiguous with prefix `if` expressions.

```flurry
-- Compile-time errors:
-- fn bad_guard(x: i32) -> i32 { return x if x > 0; 0 }   -- use `while`, not `if`
-- let bad_val = while true { break 42; }                  -- `while` is a statement; `break` has no value
```

Loop labels share Flurry's unified lexical namespace with variables: declaring a local `let row = ...;` inside `for :row ...` shadows the label `:row`, and `break row;` will be rejected statically rather than skipping past the local variable.

## Pattern-Driven Branching and Loops

When only one pattern matters—or when a loop should keep running while a pattern keeps matching—use the `is ... do` forms or `let ... else`.

### `if expr is pat do { ... }`

Single-pattern branching requires the `do` keyword and a brace block (and accepts an optional `else`):

```flurry
fn extract_number(tok: Token) -> i64 {
    if tok is .number(n) do {
        n
    } else {
        0i64
    }
}

-- Compile-time error: `do` is mandatory in `if ... is`
-- if tok is .number(n) { n }
```

### `while expr is pat do { ... }`

`while ... is ... do` evaluates the scrutinee on every iteration and runs the loop body as long as the pattern matches (exiting cleanly on mismatch):

```flurry
struct Countdown {
    remaining: u32,
}

impl Countdown {
    fn next(*self) -> ?u32 {
        return null while self.remaining.* == 0u32;
        let current = self.remaining.*;
        self.remaining.* = current - 1u32;
        current
    }
}

fn sum_countdown(start: u32) -> u32 {
    var cd = Countdown { remaining: start }
    var total: u32 = 0u32;
    while cd.next() is n? do {
        total += n;
    }
    total
}
```

A multi-arm form `while :pump source.poll() is do { .data(x)? => ..., .done? => break pump }` also repeats as long as any listed arm matches and exits automatically when none match.

### `let pat = expr else { ... }`

Use `let ... else` to bind a refutable pattern in the current scope and diverge immediately if matching fails. The `else` block **must diverge** (`return`, `break`, `continue`, or a `never`-typed call), and because it ends with `}`, no trailing semicolon follows it:

```flurry
fn parse_port_pair(input: str) -> ?Tuple<u16, u16> {
    let (left, right)? = input.split_once(":") else {
        return null;
    }
    let a = left.parse<u16>()! { _ => return null }
    let b = right.parse<u16>()! { _ => return null }
    (a, b)
}

-- Compile-time error: `else` block must diverge
-- fn bad_let_else(opt: ?u32) -> u32 {
--     let n? = opt else { 0u32 }
--     n
-- }
```

## Key Takeaways

- `if` and `when` are expressions (`when` has no scrutinee); `for` and `while` are statements with no `break` value.
- Postfix `expr match { ... }` must be exhaustive; pattern guards use `if` (`pat if cond`).
- Prefer flat jump guards (`return x while cond;`, `break label while cond;`, `continue label while cond;`) over nested single-exit `if` blocks.
- Use `if expr is pat do { ... }`, `while expr is pat do { ... }`, and `let pat = expr else { diverge }` (no trailing `;` after `}`) for refutable matching.

---

**Previous:** [02. Structs, Enums, Tuples, and Type Aliases](02-structs-enums-and-tuples.md) · **Index:** [Tutorial Home](README.md) · **Next:** [04. Native Optionals and Error Handling](04-optionals-and-error-handling.md)

**Authoritative References:** [Basic Control Flow](../docs/control-flow/basic.md) · [Pattern Matching](../docs/control-flow/pattern-matching/index.md) · [Idiomatic Code Style](../docs/style/idiomatic-code.md)
