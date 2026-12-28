# Construction Macros

**Languages:** English · [简体中文](../../i18n/zh-CN/docs/macro/construction-macro.md)

## Overview

Construction macros form the structured pillar of Flurry's **frontend syntax programmability layer**. Alongside lightweight lexical [Template Macros](./template-macro.md), semantic [Compile-Time Computation](../comptime/index.md), and typed [Contextual Modal Type Theory (CMTT)](../cmtt/index.md), construction macros give developers programmable, compile-time control over **surface syntax and source-code construction** before semantic elaboration begins.

A central challenge in macro design is input granularity:

- **Too coarse** (forcing every macro to parse raw text or untyped tokens) pushes fragile ad-hoc parsing onto every macro author and weakens IDE syntax intelligence.
- **Too fine** (forcing every macro to accept only pre-parsed host-language AST nodes) blocks domain-specific languages (DSLs), embedded data formats, and raw literals whose lexical grammar differs from the host language.

Flurry resolves this trade-off by offering **four explicit input granularities**—**Flurry AST**, **PEG grammar**, **raw `TokenBuffer`**, and **raw source text**—all authored in ordinary `comptime` Flurry and unified around a single output carrier: `TokenBuffer`. Authors choose the exact granularity their syntax extension requires:

1. Need typed Flurry expressions, patterns, or declarations? Use **AST input** (`@define_macro1`).
2. Need a custom embedded DSL that still composes with Flurry grammar rules? Use **PEG input** (`@define_macro2`).
3. Need direct token manipulation without fixed grammar constraints? Use **raw token input** (`^macro3`).
4. Need verbatim characters before Flurry lexing runs (such as raw strings, shaders, SQL, or assembly)? Use **raw source-text input** (`^macro4`).

---

## Syntax

This section lists the surface forms for importing, defining, invoking, and constructing outputs for construction macros. Ordinary Flurry code inside macro handlers reuses the [Global Grammar](../grammar/syntax).

```text
macro_import         -> @use path
ast_macro_call       -> @path(argument*)
block_macro_call     -> @path { macro_input }
token_buffer         -> {{ token_part* }}
token_part           -> token
                      | $expr
ast_macro_definition -> @define_macro1 { mapping_definition }
peg_macro_definition -> @define_macro2 { peg_rule* mapping_definition }
```

Syntactic clarifications:

- **`mapping_definition` and `peg_rule`:** Both are structured inputs parsed by `@define_macro1` and `@define_macro2` themselves; they do **not** add anonymous function syntax or PEG rules to Flurry's global expression/declaration grammar.
- **Attributes for token and raw-text macros:** Raw token macros and raw source-text macros mark a `comptime fn` conforming to the expected signature with `^macro3` or `^macro4` (imported from `attrs.macros`; see [Official Attribute Key Registry](../comptime/official-attribute-keys.md)).
- **Delimiters and statement termination:** `@use` macro imports terminate with `;`. At macro call sites, surrounding punctuation and delimiters must leave the expanded token stream syntactically valid for the target grammar position.

### Summary of the Four Construction-Macro Input Modes

| Input Mode | Definition Entry | Call Form | Input Delivered to Handler | Output Type |
|---|---|---|---|---|
| **Flurry AST** | `@define_macro1` | `@path(...)` | Typed Flurry AST nodes matching the handler's parameter signature | `TokenBuffer` |
| **PEG Grammar** | `@define_macro2` | `@path { ... }` | Structured parse tree produced by the macro's `Entry` PEG rule | `TokenBuffer` |
| **Raw Tokens** | `^macro3` (`attrs.macros.macro3`) | `@path { ... }` | `TokenBuffer` | `TokenBuffer` |
| **Raw Source Text** | `^macro4` (`attrs.macros.macro4`) | `@path { ... }` | Unlexed raw source `str` | `TokenBuffer` |

### Choosing the Right Metaprogramming Layer in Flurry

Construction macros sit at a deliberate architectural boundary between lexical template macros and semantic compile-time computation:

| Need | Recommended Flurry Mechanism | Why |
|---|---|---|
| Local, one-file repetitive token boilerplate | [Template Macro](./template-macro.md) (`define` / `$macro`) | Zero script setup; pure file-local token substitution. |
| Typed Flurry syntax extensions, match-arm generators, or custom DSLs | **Construction Macro** (`@define_macro1` / `@define_macro2`) | Grammar-aware parsing ahead of semantic elaboration with strong IDE/diagnostic spans. |
| Raw token transforms or verbatim non-Flurry text blocks | **Construction Macro** (`^macro3` / `^macro4`) | Direct `TokenBuffer` or pre-lexer `str` access before Flurry lexing. |
| Generic types, reflection, layout queries, conditional codegen | [Semantic `comptime`](../comptime/index.md) | Full type information, PTC contracts, `inline` control flow, and `ComptimeVm`. |
| Composing typed runtime expressions/patterns inside explicit contexts | [CMTT](../cmtt/index.md) (`'(...)` / `~<...>`) | Contextual modal type safety guaranteed before splicing. |

---

## Normative Semantics

### Macro Preparation, Compilation Order, and `@use`

1. **Ahead-of-parse availability:** Construction macros are compiled `comptime` Flurry programs that participate directly in parsing. Consequently, every construction macro must be compiled and ready **before** any source file invoking it is parsed.
2. **Where macros live:** Construction macros may be imported from:
   - **Dependency packages** built prior to the current package, or
   - The current package's **`scripts/`** directory, which the build pipeline compiles before `src/` (see [Configuration and Scripts](../code-organization/configuration-and-scripts.md)).
3. **Dedicated macro namespace import (`@use`):** `@use path` brings macro symbols into the current source file's macro-import environment. Ordinary `use` imports runtime/comptime declarations; `@use` manages frontend macro bindings separately so the parser knows immediately which `@path` invocations exist before semantic name resolution runs.

### Input Contracts Across the Four Modes

Each input mode defines a precise contract between the compiler frontend and the macro handler:

1. **Mode 1 — Flurry AST (`@define_macro1`):**
   - The handler's parameter signature dictates *which* Flurry grammar non-terminal parses each call-site argument.
   - For example, if a parameter has type `meta.ast.FlurryPattern` (or variadic `Repetition<meta.ast.FlurryPattern>`), the parser parses each call-site argument directly under Flurry's **pattern grammar**—never parsing it blindly as an expression and trying to reinterpret it afterward.
   - Because the expected syntactic category is known upfront, editors and tooling can provide accurate syntax highlighting, completion, and diagnostics inside `@macro(...)` arguments.
2. **Mode 2 — PEG Grammar (`@define_macro2`):**
   - The macro defines one or more Parsing Expression Grammar (PEG) rules, designating `Entry` as the root rule applied to the tokens inside `@path { ... }`.
   - PEG rules may reuse Flurry's own grammar non-terminals (such as `FlurryExtendedStatement`, `FlurryExpr`, or `FlurryPattern`) alongside custom DSL syntax.
   - PEG operators include ordered choice (`|`), sequence (`~`), zero-or-more repetition (`*`), and optional (`?`). Ordered choice attempts alternatives strictly in the order written, ensuring unambiguous parsing without shift/reduce ambiguity.

   | PEG Combinator | Syntax | Semantics |
   |---|---|---|
   | Sequence | `A ~ B` | Matches `A`, then immediately matches `B` against remaining tokens. |
   | Ordered choice | `A \| B` | Attempts `A` first; tries `B` **only** if `A` fails (deterministic, never ambiguous). |
   | Zero-or-more repetition | `A*` | Greedily matches `A` zero or more times, producing a `Repetition<...>`. |
   | Optional | `A?` | Matches `A` once if possible, otherwise succeeds consuming zero tokens. |
   | Host grammar reuse | `FlurryExpr`, `FlurryPattern`, `FlurryExtendedStatement`, ... | Delegates directly to Flurry's own parser rules, returning typed `meta.ast.*` nodes. |
3. **Mode 3 — Raw Tokens (`^macro3`):**
   - The frontend lexes the braced input into a `TokenBuffer` and passes it directly to the `comptime fn` handler without imposing an AST or PEG parse tree.
   - Ideal when a macro needs flexible token-stream inspection, custom grouping, or pass-through wrapping.
4. **Mode 4 — Raw Source Text (`^macro4`):**
   - The frontend captures the exact character slice inside `@path { ... }` **before** Flurry's regular lexer runs and passes it as `str`.
   - Input text does **not** need to conform to Flurry's lexical rules—tokens such as unmatched `$`, `@`, `^`, raw line breaks, or foreign-language punctuation are preserved verbatim.

### Output Construction (`{{ ... }}` and `$expr`) and Post-Expansion Checking

1. **Unified `TokenBuffer` output:** Every construction macro handler returns a `TokenBuffer`.
2. **Quasi-quoted token buffers (`{{ ... }}`):** The `{{ ... }}` literal builds a `TokenBuffer` from fixed tokens interleaved with `$expr` interpolations. Each `$expr` converts its value (such as an existing `TokenBuffer`, an AST node, or a `Repetition<...>`) into tokens via its token-conversion representation and splices them in order.
3. **Re-entry into full compilation:** The returned `TokenBuffer` is spliced back into the exact syntactic position of the `@path` call and continues through:
   - Enclosing syntax parsing (a macro may legitimately emit a syntactic fragment such as a match arm prefix rather than only a complete standalone expression);
   - Ordinary lexical name resolution;
   - `normalization` and `instantiation` type, stage, purity, and resource checking.
4. **No soundness bypass:** Returning a `TokenBuffer` **never** certifies that the generated code is syntactically valid, well-scoped, or well-typed. Every downstream language check applies identically to macro-generated code.
5. **Strict stage separation:** Input parsing, macro handler execution, and `TokenBuffer` assembly happen strictly at `comptime`. Any runtime expressions inside the emitted code execute strictly at `runtime` in the compiled program. Side effects of macro execution and side effects of generated runtime code never mix.

---

## Common Examples

### Mode 1: Parsing Flurry Pattern AST Nodes (`@define_macro1`)

In a macro script (`scripts/` or macro dependency package):

```flurry
@use meta.macros.*;

const alternatives = @define_macro1 {
    fn(...patterns: Repetition<meta.ast.FlurryPattern>) -> TokenBuffer {
        let combined_pattern = patterns.fold({{ (not _) }}, |acc, pattern_ast| {
            {{ $acc or $pattern_ast }}
        });

        {{ $combined_pattern => }}
    }
}
```

In a source file that imports `alternatives`:

```flurry
@use my_macros.alternatives;

test match_alternatives {
    let answer = "yes";
    if answer is do {
        @alternatives("yes", "Y") println("accepted"),
        _ => println("unknown"),
    }
}
```

`alternatives` folds the parsed `FlurryPattern` nodes into an `or`-pattern followed by `=>`, leaving the arm body (`println("accepted")`) to be parsed directly from the call site. Because the macro's signature specifies `FlurryPattern`, both the parser and IDE know immediately that `"yes"` and `"Y"` are patterns.

#### Mode 1 Extended Example: Multi-Argument Typed Expression Macro

`@define_macro1` also accepts fixed typed AST parameters (such as `FlurryExpr`), allowing macros to parse each argument under Flurry's expression grammar before splicing them into generated control flow:

```flurry
@use meta.macros.*;

const clamp_pair = @define_macro1 {
    fn(value: meta.ast.FlurryExpr, bound: meta.ast.FlurryExpr) -> TokenBuffer {
        {{
            do {
                let __val = $value;
                let __bound = $bound;
                if __val > __bound { __bound } else { __val }
            }
        }}
    }
}
```

In a caller file:

```flurry
@use my_macros.clamp_pair;

fn cap_timeout(raw: u32, max_ms: u32) -> u32 {
    @clamp_pair(raw, max_ms)
}
```

Notice two contrasts with a lexical [Template Macro](./template-macro.md):
- `value` and `bound` are validated as syntactically well-formed `FlurryExpr` AST nodes **before** the handler executes.
- Binding `__val` and `__bound` inside a `do { ... }` block guarantees single evaluation of each argument expression when expanded into `cap_timeout`.

### Mode 2: Enforcing a Custom PEG Entry Rule (`@define_macro2`)

```flurry
@use meta.macros.*;
use meta.ast.*;

const statements = @define_macro2 {
    Entry -> FlurryExtendedStatement*;

    fn(body: Repetition<meta.ast.FlurryExtendedStatement>) -> TokenBuffer {
        {{ $body }}
    }
}
```

In a file importing `statements`:

```flurry
@use my_macros.statements;

test run_statements {
    @statements {
        println("first");
        println("second");
    }
}
```

Unlike a raw-token macro, `@statements { ... }` validates that its braced body conforms to `FlurryExtendedStatement*` before invoking the handler.

#### Mode 2 Extended Example: Combining PEG Rules with Flurry Expressions

PEG rules scale naturally to small embedded DSLs that mix custom punctuation with full Flurry expressions parsed by `FlurryExpr`:

```flurry
@use meta.macros.*;
use meta.ast.*;

const route_table = @define_macro2 {
    Entry -> Route*;
    Route -> FlurryIdent ~ "=>" ~ FlurryExpr ~ ";"?;

    fn(routes: Repetition<Route>) -> TokenBuffer {
        routes.fold({{ }}, |acc, r| {
            let name = r.field_0;
            let expr = r.field_2;
            {{ $acc const $name = $expr; }}
        })
    }
}
```

In a source file importing `route_table`:

```flurry
@use my_macros.route_table;

@route_table {
    HEALTH => 200;
    NOT_FOUND => 404;
    INTERNAL => 500
}
```

Because `Route` uses `FlurryIdent`, `FlurryExpr`, sequence (`~`), and optional trailing semicolon (`";"?`), syntax errors inside an expression (such as `200 +`) are reported directly against `FlurryExpr` at the exact source column rather than as opaque token-stream failures.

### Mode 3: Direct `TokenBuffer` Pass-Through (`^macro3`)

Inside a macro script where `attrs.macros.macro3` is in scope:

```flurry
use attrs.macros.macro3;

^macro3
comptime fn passthrough(tokens: TokenBuffer) -> TokenBuffer {
    tokens
}
```

In a file importing `passthrough`:

```flurry
@use my_macros.passthrough;

@passthrough {
    const ANSWER: i32 = 42;
}
```

The handler performs no AST or PEG parsing of its own; once the returned `TokenBuffer` is spliced back at declaration position, `const ANSWER: i32 = 42;` undergoes ordinary parsing and type checking.

### Mode 4: Raw Source-Text Input (`^macro4`) — Built-In Raw Strings

The built-in raw string macros demonstrate `^macro4` accepting characters that need not satisfy Flurry's ordinary lexical rules:

```flurry
const SAMPLE = @builtin.str.raw {
    name = sample
    description = punctuation: $ @ ^
}

const ALIGNED = @builtin.str.raw_aligned {
    line 1: $ @ ^
      line 2 (indented)
};
```

Exact whitespace contract of the two built-in raw string macros:

- **`@builtin.str.raw`:** Preserves the raw source text verbatim without lexical interpretation of `$`, `@`, `^`, or escape sequences.
- **`@builtin.str.raw_aligned`:** Processes the raw source text before producing a string literal token:
  1. Drops a blank first line immediately following `{`.
  2. Computes and removes the longest common horizontal indentation (` ` / `\t`) across non-empty content lines so the block left-aligns cleanly while preserving relative indentation.
  3. When the closing `}` sits on its own line, removes that closing line's indentation while **preserving the trailing newline** of the preceding content line. Thus `ALIGNED` above evaluates to `"line 1: $ @ ^\n  line 2 (indented)\n"`.

Both macros splice a valid string expression into the surrounding code without modifying the host grammar.

### Rejected Construction-Macro Patterns

```flurry
-- Rejected: `@define_macro1` uses parentheses `@path(...)`, not braces `@path { ... }`.
-- @alternatives { "yes", "Y" }

-- Rejected: a construction macro handler must return `TokenBuffer`, not an arbitrary runtime value.
-- ^macro3
-- comptime fn bad_return(tokens: TokenBuffer) -> i32 {
--     42
-- }

-- Rejected: invoking a construction macro without importing it via `@use`
-- (ordinary `use` does not populate the frontend macro namespace).
-- use my_macros.alternatives;
-- test bad_import {
--     let x = "yes";
--     if x is do {
--         @alternatives("yes") println("ok"),
--         _ => {},
--     }
-- }

-- Rejected: returning syntactically or semantically ill-typed tokens does NOT
-- bypass downstream checking—the expanded code fails type checking at the call site.
-- ^macro3
-- comptime fn emit_type_error(_tokens: TokenBuffer) -> TokenBuffer {
--     {{ let bad: bool = 123; }}
-- }
```

### Detailed Walkthrough: `@builtin.str.raw_aligned` Normalization Rules

Because `@builtin.str.raw_aligned` operates in Mode 4 (`^macro4`), it sees the exact source characters before Flurry's lexer runs. Its alignment algorithm proceeds in four deterministic steps:

| Step | Operation on Raw Source Slice | Example Effect |
|---|---|---|
| 1. Leading blank line | If the first line immediately after `{` contains only horizontal whitespace and a newline, drop it. | Discards the newline right after `@builtin.str.raw_aligned {`. |
| 2. Closing brace line | If the closing `}` sits on its own line preceded only by horizontal whitespace, strip that final indentation segment while **keeping** the preceding line's trailing `\n`. | Leaves `\n` after `line 2 (indented)`. |
| 3. Common indent calculation | Scan all non-empty content lines and compute the common leading prefix of horizontal whitespace (` ` / `\t`). | Finds 4 spaces common to `line 1` and `line 2`. |
| 4. Dedent & emit | Remove the common prefix from each content line and emit a single Flurry string literal token into the returned `TokenBuffer`. | Produces `"line 1: $ @ ^\n  line 2 (indented)\n"`. |

Notice that because `$`, `@`, `^`, and backslashes are never lexed as Flurry punctuation or escape sequences prior to Mode 4 capture, embedded shell snippets, regexes, SQL queries, and configuration templates retain every character untouched.

### End-to-End Compilation Lifecycle of a Construction Macro

The build pipeline enforces a strict topological order across scripts and source modules:

```text
1. Dependency macro packages / current package `scripts/*.fl`
       │  (compiled as `comptime` programs; metadata registered via `attrs.macros.*`)
       ▼
2. Source file `src/*.fl` declares `@use ...`
       │  (populates file-local macro symbol table before parsing body)
       ▼
3. Parser encounters `@path(...)` or `@path { ... }`
       │  (dispatches to AST / PEG / TOKENS / SOURCE `prepare_input`)
       ▼
4. `ComptimeVm` executes macro handler within execution budget
       │  (verifies return type is `TokenBuffer`)
       ▼
5. Returned `TokenBuffer` re-enters parser at exact call-site grammar position
       │  (preserves dual provenance: call site + macro definition + argument spans)
       ▼
6. Ordinary name resolution -> `normalization` -> `instantiation` -> IIR -> native codegen
```

---

## Design Comparison Across Systems Languages

| Language | Comparable Mechanism and Key Architectural Difference |
|---|---|
| Rust | Procedural macros accept and return untyped `TokenStream`s; Flurry construction macros additionally allow signature-driven Flurry AST parsing (`@define_macro1`), grammar-checked PEG rules (`@define_macro2`), and unlexed raw source text (`^macro4`) alongside raw `TokenBuffer`s (`^macro3`). ([Rust Procedural Macros](https://doc.rust-lang.org/reference/procedural-macros.html)) |
| Zig | Focuses compile-time metaprogramming on `comptime` types and values without a multi-granularity frontend syntax-extension layer; Flurry construction macros complement `comptime` by generating structured source syntax prior to semantic elaboration. ([Zig `comptime`](https://ziglang.org/documentation/master/#comptime)) |
| C | Preprocessor macros perform flat token substitution without language-integrated AST/PEG handlers; Flurry compiles typed `comptime` macro handlers ahead of parsing and validates their inputs and outputs cleanly. ([C Preprocessor Macros](https://gcc.gnu.org/onlinedocs/cpp/Macros.html)) |
| C++ | Combines `#define` textual preprocessing with template instantiation, neither offering native AST/PEG macro inputs; Flurry construction macros run typed frontend transformations returning `TokenBuffer`s checked by the full compiler pipeline. ([C++ Macro Replacement](https://eel.is/c++draft/cpp.replace)) |

---

## Runtime Implementation Guidelines

The target runtime executes **only the expanded, checked, and instantiated program**—never macro input parsers, PEG engines, or `TokenBuffer` builders:

1. Obtain the fully expanded, normalized, and instantiated code produced downstream of macro expansion.
2. Preserve all calls, control flow, memory effects, and resource cleanup operations present in the expanded code.
3. Apply ordinary target optimizations strictly under semantics-preserving rules.
4. Charge runtime cost solely to the generated runtime operations (logging, allocation, arithmetic, etc.) according to their own contracts.

**Runtime Invariant:** Compile-time side effects inside macro scripts and runtime side effects inside generated code belong strictly to their respective stages. The fact that code originated from a construction macro never licenses hoisting its runtime operations to compile time.

---

## Compiler Implementation Guidelines

### Macro Preparation and Frontend Parsing Interface

Construction macros integrate directly into the parser frontend:

1. **Pre-compilation & `@use` symbol table:** Compile macro definitions from dependency packages and package-local `scripts/`, populating each file's `@use` macro environment before parsing dependent source files.
2. **Call-site recognition:** Recognize `@path` in macro-eligible syntactic positions and record the active grammar context expected at that call site.
3. **Delimiter & input validation:** Inspect the resolved macro's input descriptor (`AST`, `PEG`, `TOKENS`, or `SOURCE`), verify matching delimiters (`(...)` vs. `{ ... }`), and prepare the structured input.
4. **Comptime execution:** Execute the macro's `comptime` handler within budget and verify that it returns a valid `TokenBuffer`.
5. **Contextual re-splicing:** Feed the returned `TokenBuffer` back into the parser at the exact call position so enclosing syntax constructs parse seamlessly.
6. **Full downstream checking:** Run ordinary lexical name resolution, `normalization`, and `instantiation` over the resulting HIR.

**Structured Error Attribution:** Source spans must link the call site, macro definition, and every emitted token fragment. Four distinct failure boundaries must be diagnosed separately—never collapsed into a generic "missing punctuation" error in surrounding code:

| Failure Boundary | Trigger Condition | Required Diagnostic Provenance |
|---|---|---|
| **1. Input grammar mismatch** | Call-site input fails `@define_macro1` AST rule or `@define_macro2` PEG `Entry` rule (or uses wrong delimiters) | Call-site token span + expected AST node type or PEG rule name. |
| **2. Handler execution failure** | Macro `comptime fn` triggers compile error or exhausts execution budget | Call-site span + macro handler stack trace + budget context. |
| **3. Output contract violation** | Handler fails to return a valid `TokenBuffer` (or `$expr` token conversion fails) | Macro definition return/splice span + originating call site. |
| **4. Post-expansion error** | Expanded tokens fail outer parsing, name resolution, type/stage/purity, or resource checking | Dual span showing both the expanded token in the macro body and the invoking call site/argument. |

### Input-Mode Dispatch Algorithm

```text
prepare_input(mode, source_region, descriptor):
    if mode == AST:
        return parse_flurry_nodes(source_region, descriptor.parameter_rules)
    if mode == PEG:
        tokens = obtain_tokens(source_region)
        return parse_entry(tokens, descriptor.entry_rule)
    if mode == TOKENS:
        return obtain_tokens(source_region)
    if mode == SOURCE:
        return original_source_text(source_region)
```

**Precondition:** `source_region` is delimited by balanced call boundaries before mode dispatch. For `SOURCE` (`^macro4`), the frontend **must** slice the exact raw character stream before regular lexing—never reconstruct a lossy approximation by re-printing lexed tokens (which would corrupt whitespace, comments, or non-Flurry punctuation).

### `TokenBuffer` Interpolation, Cost Accounting, and Caching

1. Traverse static token segments and `$expr` splice segments in `{{ ... }}` in source order.
2. Convert each `$expr` using its type's token-conversion protocol, recording the source expression span if conversion fails.
3. Concatenate output segments while preserving per-token origin spans (macro definition vs. caller argument).
4. Splice the resulting buffer directly into the call site without assuming every macro expands to a single complete expression.
5. Pass the resulting AST/HIR through full semantic verification; macro expansion never bypasses type, stage, visibility, or safety checks.

#### Supported `$expr` Interpolation Conversions Inside `{{ ... }}`

| Interpolated Value Type | Token Materialization Behavior | Origin Span Preserved |
|---|---|---|
| `TokenBuffer` | Appends contained token sequence verbatim in order. | Original spans of each token inside the buffer. |
| Typed `meta.ast.*` node (e.g., `FlurryPattern`, `FlurryExpr`, `FlurryIdent`) | Serializes the AST node back into its token representation. | Caller source span of the parsed AST node. |
| `Repetition<T>` | Materializes each element sequentially via `T`'s token conversion. | Per-element caller spans in repetition order. |
| Non-convertible `comptime` type | Compile error at the `$expr` splice site inside the macro handler. | Points directly to the failing `$expr` in the macro definition. |

**Complexity and Caching Invariants:**

- Let $N$ be the input length, $F$ the handler's execution cost, and $E$ the output `TokenBuffer` length. Total compilation cost accounts separately for input parsing, handler cost $F$, output materialization ($O(E)$), and downstream parsing/checking. Using `TokenBuffer` as the output carrier never implies $O(N)$ overall macro cost. If the PEG engine employs packrat memoization, its memoization table must be accounted for in compiler memory budgets.
- Track resource budgets and expansion chains across nested macro calls and dependency preparation.
- Memoizing macro executions must respect full dependency and purity contracts—never cache arbitrary macro executions solely by macro name and raw input text when hidden dependencies or diagnostics exist.
