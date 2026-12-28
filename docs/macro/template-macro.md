# Template Macros

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/macro/template-macro.md)

## Overview

Template macros form the lightweight, lexical tier of Flurry's **frontend syntax programmability layer**. While [Construction Macros](./construction-macro.md) compile full `comptime` Flurry programs to parse ASTs, run PEG grammars, or inspect raw text, many repetitive boilerplate patterns—generating families of tiny functions, stamping out uniform constant tables, or wrapping repeated diagnostic calls—need nothing more than local, zero-ceremony token substitution.

Template macros solve exactly that problem with three deliberate design constraints:

1. **Pure token-level substitution:** Parameters capture raw token sequences from the source stream without evaluating expressions or checking types during expansion.
2. **File-local, source-order scoping:** Every template macro lives strictly inside the file where it is defined and must be defined before it is invoked, keeping local abstractions self-contained and easy to audit.
3. **Explicit `$` call-site marker:** Every invocation begins with `$`, making lexical expansion immediately visible to readers without consulting external definitions.

To understand any template macro invocation, substitute its captured argument tokens directly into the replacement body and read the resulting Flurry code. Whenever a macro needs grammar-aware parsing, AST inspection, cross-file export, or compile-time computation, use a [Construction Macro](./construction-macro.md) or [Compile-Time Computation](../comptime/index.md) instead.

---

## Syntax

The local surface grammar for template macros is:

```text
template_macro_definition -> define id integer { token* }
                           | define id integer ... { token* }
                           | define id(id*) { token* }

fixed_template_call       -> $id token*
repeated_template_call    -> $id token* $
named_template_call       -> $id(token*)

template_macro_parameter  -> $integer
                           | $id
```

Here `token*` denotes a raw sequence of lexical tokens, **not** a parsed Flurry expression list.

| Form | Definition Syntax | Invocation Syntax | Parameter References | Capture Semantics |
|---|---|---|---|---|
| **Fixed count** | `define name N { ... }` | `$name t0 t1 ... t(N-1)` | `$0` .. `$(N-1)` | Captures the exact next `N` tokens after `$name`. |
| **Repeated groups** | `define name N ... { ... }` | `$name g0 ... gk $` | `$0` .. `$(N-1)` | Captures tokens up to the closing `$` in consecutive groups of `N`; expands the body once per group and concatenates outputs. |
| **Named parameters** | `define name(p0, p1, ...) { ... }` | `$name(seq0, seq1, ...)` | `$p0`, `$p1`, ... | Captures comma-separated multi-token sequences inside `(...)`, one per named parameter. |

Replacement bodies may emit complete declarations, statements, expressions, or syntactic fragments. Once expanded, all resulting fields, parameters, and statements obey the [Global Grammar](../grammar/syntax) and [Grammar Style](../grammar/index.md) delimiter rules.

---

## Normative Semantics

### File-Local Visibility and Source Ordering

1. **Single-file scope:** Template macros are visible **only** within the source file in which they are declared. They are never exported across modules or packages (cross-module syntax extensions belong to construction macros via `@use`).
2. **Define-before-use:** A template macro must appear lexically earlier in the file than any `$name` invocation referencing it.
3. **Explicit call marker (`$`):** Template macro invocations always begin with `$`. Identifiers without `$` are never expanded as template macros.

### Lexical Token Capture (No Premature Evaluation or Parsing)

Template macro capture and substitution operate strictly on **lexical tokens**, prior to AST construction and type checking:

- The expander does **not** check whether a captured token sequence is a valid expression, pattern, type, or declaration.
- Syntactic and semantic validity are checked strictly **after** the substituted tokens are spliced back into the call site's surrounding grammar context.

### Fixed-Count Capture (`define name N { ... }`)

1. Captures the exact `N` tokens immediately following `$name`.
2. Parameter references inside the replacement body are zero-indexed: `$0`, `$1`, ..., `$(N-1)`.
3. **Multiple-substitution semantics (no implicit memoization):** A parameter such as `$0` may appear multiple times in the replacement body; each occurrence inserts a full copy of the captured token(s). If the expanded program therefore evaluates an expression multiple times, runtime behavior follows the expanded program—token substitution **never** evaluates an argument once and reuses its result.

### Repeated-Group Capture (`define name N ... { ... }`)

1. Collects all tokens between `$name` and the mandatory terminating `$` marker.
2. Partitions the collected tokens sequentially into fixed-size groups of `N` tokens each.
3. Independently substitutes each group's `N` tokens into `$0` .. `$(N-1)` of the replacement body and concatenates the expanded token sequences in input group order.
4. If the token count before `$` is not an exact multiple of `N`, or if the closing `$` terminator is missing, expansion fails with a compile error.

### Named-Parameter Capture (`define name(p0, p1, ...) { ... }`)

1. Captures parenthesized argument lists separated by commas, mapping each parameter name to its entire captured **multi-token sequence** (respecting balanced delimiters within each argument).
2. Substitutes `$param_name` inside the replacement body with that full token sequence.
3. Unlike fixed-count capture—where each numbered slot `$k` binds exactly one token—a named parameter may bind an arbitrarily long token sequence (such as `1 + 2` or a compound call expression).

### Expansion Re-Entry and Full Semantic Checking

Expanded tokens splice directly back into the lexer/parser stream at the exact call location:

- A template macro may generate complete top-level items, local statements, expressions, or incomplete syntactic fragments completed by adjacent tokens at the call site.
- Expansion **never** exempts the generated code from lexical scoping, name resolution, type checking, stage checking, purity verification, or control-flow/resource rules.

---

## Common Examples

### Fixed-Count Capture: Generating Constant Functions from Two Tokens

```flurry
define constant_function 2 {
    fn $0() -> i32 {
        $1
    }
}

$constant_function one 1
$constant_function two 2
```

Each invocation captures two tokens: the function identifier (`$0`) and the return literal (`$1`). After substitution, the parser receives two ordinary functions returning `1` and `2`:

```flurry
fn one() -> i32 {
    1
}

fn two() -> i32 {
    2
}
```

### Repeated-Group Capture: Generating a Table of Constants

```flurry
define constants 2 ... {
    const $0 = $1;
}

$constants FIRST 1 SECOND 2 THIRD 3 $
```

The six tokens before the closing `$` partition into three 2-token groups—`(FIRST, 1)`, `(SECOND, 2)`, and `(THIRD, 3)`—expanding into three `const` declarations whose trailing semicolons come directly from the template body:

```flurry
const FIRST = 1;
const SECOND = 2;
const THIRD = 3;
```

### Named-Parameter Capture: Forwarding a Multi-Token Expression

```flurry
define print_value(value) {
    println("{}", $value);
}

test print_sum {
    $print_value(1 + 2)
}
```

Here `value` captures the three-token sequence `1 + 2` and splices it verbatim into the `println` argument position.

### Multiple Substitution Re-Evaluates Arguments

Because template macros substitute tokens rather than values, referencing a parameter twice executes its expression twice in the expanded code:

```flurry
define add_twice(expr) {
    ($expr) + ($expr)
}

fn demo(counter: *u32) -> u32 {
    -- Expands to: (bump(counter)) + (bump(counter))
    -- Calls `bump(counter)` twice at runtime; never caches the first result.
    $add_twice(bump(counter))
}
```

When single-evaluation semantics are required, bind the value to a `let` inside a block or write an ordinary function or `inline` function instead.

### Rejected Template Macro Patterns

```flurry
-- Rejected: out-of-range parameter index `$2` in a 2-token template macro.
-- define bad_index 2 {
--     const $0 = $2;
-- }

-- Rejected: repeated group macro expects multiples of 2 tokens before `$`,
-- but receives 3 tokens (`A 1 B`).
-- $constants A 1 B $

-- Rejected: missing closing `$` terminator on a repeated-group invocation.
-- $constants A 1 B 2

-- Rejected: use before definition violates source-order visibility inside the file.
-- $late_macro 1
-- define late_macro 1 {
--     const X = $0;
-- }

-- Rejected: fixed-count macro expects 2 tokens, but reaches EOF after 1 token.
-- $constant_function only_one_token
```

### Fixed-Count Single Token vs. Named Multi-Token Capture

A common source of confusion when first authoring template macros is the difference between a fixed numbered slot (`$0`) and a named parameter (`$value`):

```flurry
define single_token 1 {
    const RESULT = $0;
}

define multi_token(expr) {
    const RESULT = $expr;
}

-- Valid: `42` is a single token.
$single_token 42

-- Subtle pitfall if written as `$single_token 1 + 2`:
-- `$0` captures ONLY `1`, leaving `+ 2` outside the expanded declaration:
--     const RESULT = 1; + 2   -- syntax error!
-- Use a named parameter whenever an argument may span multiple tokens:
$multi_token(1 + 2)
```

| Capture Kind | Tokens Captured per Parameter | Delimiter Awareness | Typical Use Case |
|---|---|---|---|
| `define m N { ... }` | Exactly **1** token per `$k` | None (raw next token) | Identifier + literal pairs, enum/function stubs |
| `define m N ... { ... }` | Exactly **1** token per `$k`, repeated per group of `N` up to `$` | Terminated by closing `$` | Tables of constants, register maps, repetitive declarations |
| `define m(p0, p1) { ... }` | Arbitrary multi-token sequence per `$pi` | Balanced `(...)`, `[...]`, `{...}` inside each comma-separated argument | Forwarding arbitrary expressions, types, or statements |

### Template Macros vs. Construction Macros vs. `inline fn`

| Task | Best Construct | Rationale |
|---|---|---|
| Generating repetitive declarations inside one file | **Template Macro** (`define`) | Minimal syntax; pure lexical expansion; zero build-script overhead. |
| Inspecting AST structure, parsing a DSL, or exporting a macro across modules | [Construction Macro](./construction-macro.md) (`@define_macro1/2`, `^macro3/4`) | Cross-module via `@use`; grammar-aware input validation. |
| Factoring runtime logic with single-evaluation guarantee and type safety | Ordinary `fn` / `inline fn` / `comptime fn` | Evaluates arguments once; checked at definition site; no token-duplication hazards. |

---

## Design Comparison Across Systems Languages

| Language | Comparable Mechanism and Key Architectural Difference |
|---|---|
| Rust | `macro_rules!` captures typed syntactic fragments (`expr`, `pat`, `ty`, etc.) with hygienic matching; Flurry template macros deliberately remain lightweight raw token substitution, delegating grammar-aware and AST-typed syntax generation to [Construction Macros](./construction-macro.md). ([Rust Declarative Macros](https://doc.rust-lang.org/reference/macros-by-example.html)) |
| Zig | Uses `comptime` for compile-time parameterization without a lexical token-template facility; Flurry template macros additionally generate arbitrary pre-parse source fragments directly in the token stream. ([Zig `comptime`](https://ziglang.org/documentation/master/#comptime)) |
| C | Function-like `#define` macros substitute named arguments into token sequences; Flurry additionally provides fixed-token-count (`N`) and repeated-group (`N ...`) capture forms, enforces file-local visibility, and marks every invocation explicitly with `$`. ([C Macro Arguments](https://gcc.gnu.org/onlinedocs/cpp/Macro-Arguments.html)) |
| C++ | Preprocessor `#define` macros leak across `#include` boundaries globally until `#undef`; Flurry constrains template macros strictly to single-file source-order visibility. ([C++ Macro Replacement](https://eel.is/c++draft/cpp.replace)) |

---

## Runtime Implementation Guidelines

Template macros have **zero runtime representation** and **no runtime call mechanism**. Generated binaries execute exclusively the fully expanded program:

1. Obtain the source code after template expansion, parsing, semantic checking, and instantiation complete.
2. Apply standard runtime semantics to every duplicated expression, declaration, and control-flow construct emitted by expansion.
3. Merge or eliminate duplicate computations **only** when ordinary semantics-preserving optimizer rules (such as runtime purity `P3`/`P4` and common subexpression elimination) justify it—never assume two expressions share a value simply because they expanded from the same macro parameter.

**Runtime Invariant:** Capturing tokens never captures a runtime value. Actual runtime cost is determined strictly by the expanded code, not by how compact the macro call looks in source.

---

## Compiler Implementation Guidelines

### Lexical Expansion Interface

Template macro expansion executes as a pass coupled to the lexical/token stream, maintaining a file-local macro environment strictly in source order:

1. **Definition registration:** On encountering `define`, validate the header form (`N`, `N ...`, or `(id*)`), verify every `$k` / `$name` reference inside `{ ... }` exists in the declared parameter set, and record the capture descriptor and body token slice in the current file's macro table.
2. **Invocation lookup:** On encountering `$id`, look up `id` strictly in the macro table populated *prior* to the invocation. Undefined names fail immediately.
3. **Argument capture:**
   - **Fixed count (`N`):** Consume exactly `N` tokens following `$id`. Fail if EOF is reached before `N` tokens are collected.
   - **Repeated groups (`N ...`):** Collect tokens until the matching closing `$`, then partition into groups of `N`. Fail on missing `$` or a non-zero remainder `count % N != 0`.
   - **Named parameters (`(id*)`):** Parse balanced parenthesized comma-separated token sequences matching the declared arity, binding each parameter name to its token slice.
4. **Substitution and concatenation:** Walk the replacement body in order, splicing captured token slices at parameter references; for repeated-group macros, repeat per group and concatenate results sequentially.
5. **Provenance-preserving re-injection:** Emit the expanded token sequence back to the frontend with dual source-span provenance linking the call site, macro definition, and originating argument tokens so downstream syntax and type diagnostics point accurately to both locations.

Every failure boundary—out-of-range parameter references, truncated input, incomplete group remainder, arity mismatch, or missing `$` terminator—must abort expansion cleanly without ever substituting uninitialized parameters.

### Substitution Algorithm and Budget Accounting

**Preconditions:** Argument capture has succeeded, and every parameter reference in `body` maps to a captured token slice in `captured`.

```text
substitute(body, captured):
    output = empty_token_buffer()
    for part in body:
        if part is a parameter_reference:
            append(output, captured[part.parameter])
        else:
            append(output, part)
    return output
```

- **Pure syntactic copy:** `substitute` neither evaluates expressions nor rewrites tokens based on types.
- **Complexity:** A single substitution takes time proportional to scanning `body` plus materializing the output token count $E$, requiring at least $O(E)$ time and space. Repeated groups and nested expansions compound total emitted tokens; implementations must never assume expansion is linear in raw input length.
- **Resource budgets and clean failure:** Maintain explicit token-count and nesting-depth budgets across expansion chains. If a budget is exceeded, emit a diagnostic reporting the expansion chain and abort—never commit a truncated token stream to the parser as if expansion succeeded.

#### Worked Trace of `substitute` on a Repeated-Group Invocation

For `$constants FIRST 1 SECOND 2 $` with `define constants 2 ... { const $0 = $1; }`:

| Group | Captured Map | Output Tokens Emitted | Provenance Attached |
|---|---|---|---|
| 1 | `{ $0 -> [FIRST], $1 -> [1] }` | `const`, `FIRST`, `=`, `1`, `;` | `const`/`=`/`;` -> macro body; `FIRST`/`1` -> call-site group 1 |
| 2 | `{ $0 -> [SECOND], $1 -> [2] }` | `const`, `SECOND`, `=`, `2`, `;` | `const`/`=`/`;` -> macro body; `SECOND`/`2` -> call-site group 2 |

Concatenating both groups yields the 10-token sequence re-injected into the parser stream with exact dual-span provenance for downstream diagnostics.
