# 26. Frontend Macros and Choosing the Right Metaprogramming Tool

**Languages:** English · [简体中文](../i18n/zh-CN/tutorial/26-frontend-macros-and-metaprogramming-map.md)

In everyday Flurry code, semantic `comptime`, structural reflection, `derive fn`, and CMTT cover the vast majority of metaprogramming needs with full type information and zero syntax-level machinery. Flurry's full-stack programmability also extends all the way to the **frontend syntax layer** through two macro tiers—**template macros** and **construction macros**—for cases where you genuinely need new surface syntax, embedded DSLs, or verbatim unlexed text blocks.

This chapter walks through both macro tiers and closes Part 4 with a practical decision matrix across every metaprogramming tool in Flurry.

## Tier 1: File-Local Template Macros (`define` / `$id`)

Template macros perform lightweight, file-local **lexical token substitution** before AST parsing. They require no separate macro script, obey strict define-before-use ordering within a single file, and mark every call site with `$` so expansion is always visible at a glance.

Three capture forms cover common local boilerplate:

| Form | Definition Syntax | Call Syntax | Captured Slots |
|---|---|---|---|
| **Fixed token count** | `define name N { ... }` | `$name t0 ... t(N-1)` | Exactly 1 token per `$0`..`$(N-1)` |
| **Repeated groups** | `define name N ... { ... }` | `$name g0 ... gk $` | Groups of `N` tokens up to closing `$` |
| **Named multi-token** | `define name(p0, p1) { ... }` | `$name(seq0, seq1)` | Balanced multi-token sequences per `$p0`, `$p1` |

```flurry
-- 1. Fixed count (2 tokens): identifier + literal.
define const_fn 2 {
    fn $0() -> i32 {
        $1
    }
}

$const_fn status_ok 200
$const_fn status_missing 404

-- 2. Repeated groups (2 tokens per group, terminated by `$`).
define error_codes 2 ... {
    const $0: u16 = $1;
}

$error_codes ERR_EOF 1u16 ERR_BAD_MAGIC 2u16 ERR_CRC 3u16 $

-- 3. Named parameter capturing an arbitrary multi-token expression.
define log_expr(expr) {
    println("value = {}", $expr);
}

test template_macro_demo {
    $log_expr(status_ok() + 1)
}
```

Keep two boundaries in mind when using template macros:

- **No single-evaluation guarantee:** Referencing `$expr` twice in a replacement body duplicates the tokens, executing the expression twice at runtime. If you need single evaluation and type checking at definition time, use `fn`, `inline fn`, or `quote fn`.
- **Full downstream checking:** Re-injected tokens still pass through Flurry's parser, name resolver, type checker, and stage checker—template macros never bypass semantic rules.

## Tier 2: Construction Macros (`@define_macro1`, `@define_macro2`, `^macro3`, `^macro4`)

Construction macros are compiled `comptime` Flurry programs that run ahead of parsing, live in dependency packages or the package's `scripts/` directory, and are imported into a source file with `@use path;` (separate from ordinary `use`, so the parser knows active macros before semantic resolution runs).

Every construction macro returns a `meta.ast.TokenBuffer`, typically assembled with quasi-quoted token literals `{{ ... }}` and `$expr` interpolations. Flurry provides **four explicit input granularities** so each macro parses at the exact level it needs:

| Mode | Definition Form | Call Form | Input Delivered to Handler |
|---|---|---|---|
| **Mode 1: Flurry AST** | `@define_macro1 { fn(...) -> TokenBuffer { ... } }` | `@path(...)` | Typed Flurry AST nodes (`FlurryExpr`, `FlurryPattern`, ...) |
| **Mode 2: PEG Grammar** | `@define_macro2 { Entry -> ...; fn(...) -> TokenBuffer { ... } }` | `@path { ... }` | Structured parse tree matching `Entry` PEG rules |
| **Mode 3: Raw Tokens** | `^attrs.macros.macro3` on `comptime fn(TokenBuffer) -> TokenBuffer` | `@path { ... }` | Lexed `TokenBuffer` |
| **Mode 4: Raw Source Text** | `^attrs.macros.macro4` on `comptime fn(str) -> TokenBuffer` | `@path { ... }` | Unlexed raw source `str` |

### Mode 1: Typed Flurry AST Input (`@define_macro1`)

In Mode 1, the handler's parameter types tell the parser which Flurry grammar rule to use for each argument, giving editors accurate highlighting and diagnostics inside `@macro(...)`:

```flurry
-- In `scripts/` or a macro dependency package:
@use meta.macros.*;

const alternatives = @define_macro1 {
    fn(...patterns: Repetition<meta.ast.FlurryPattern>) -> TokenBuffer {
        let combined = patterns.fold({{ (not _) }}, |acc, pat| {
            {{ $acc or $pat }}
        });
        {{ $combined => }}
    }
}
```

```flurry
-- In a consumer source file:
@use my_macros.alternatives;

fn accept_reply(reply: str) -> bool {
    reply match {
        @alternatives("yes", "y", "YES") true,
        _ => false,
    }
}
```

### Mode 2: Embedded DSL Parsing with PEG Rules (`@define_macro2`)

Mode 2 lets you declare Parsing Expression Grammar (PEG) rules—combining sequence (`~`), deterministic ordered choice (`|`), repetition (`*`), and optional (`?`) with built-in Flurry grammar rules (`FlurryIdent`, `FlurryExpr`, `FlurryPattern`, `FlurryExtendedStatement`):

```flurry
-- In `scripts/` or a macro dependency package:
@use meta.macros.*;
use meta.ast.*;

const route_codes = @define_macro2 {
    Entry -> Route*;
    Route -> FlurryIdent ~ "=>" ~ FlurryExpr ~ ";"?;

    fn(routes: Repetition<Route>) -> TokenBuffer {
        routes.fold({{ }}, |acc, r| {
            let name = r.field_0;
            let code = r.field_2;
            {{ $acc const $name = $code; }}
        })
    }
}
```

```flurry
-- In a consumer source file:
@use my_macros.route_codes;

@route_codes {
    HEALTH => 200u16;
    NOT_FOUND => 404u16;
    INTERNAL => 500u16
}
```

### Mode 3 and Mode 4: Raw Tokens (`^macro3`) and Raw Source Text (`^macro4`)

When you need direct token manipulation without a fixed grammar, annotate a `comptime fn(TokenBuffer) -> TokenBuffer` with `^attrs.macros.macro3`:

```flurry
-- In `scripts/` or a macro dependency package:
use attrs.macros.macro3;
use meta.ast.TokenBuffer;

^macro3
comptime fn passthrough(tokens: TokenBuffer) -> TokenBuffer {
    tokens
}
```

When you need raw characters **before Flurry's lexer runs**—such as embedded SQL, shaders, or strings containing unescaped `$`, `@`, `^`, or backslashes—use `^attrs.macros.macro4` on `comptime fn(str) -> TokenBuffer`. Flurry's built-in raw string macros use Mode 4 directly:

```flurry
const RAW_CONFIG = @builtin.str.raw {
    host = 127.0.0.1
    symbols = $ @ ^ \n
}

-- Drops the blank line after `{`, strips common leading indentation,
-- and preserves relative indentation plus the trailing newline.
const SQL_QUERY = @builtin.str.raw_aligned {
    SELECT id, name
      FROM users
     WHERE active = 1;
}
```

Like template macros, every `TokenBuffer` returned by Mode 1–4 re-enters parsing and full semantic checking. Returning ill-typed tokens never bypasses Flurry's type, stage, purity, or resource checks, and mismatched call delimiters or missing `@use` imports are diagnosed immediately:

```flurry
-- Compile-time error: Mode 1 (`@define_macro1`) uses parentheses `@path(...)`, not braces.
-- @alternatives { "yes", "y" }

-- Compile-time error: ordinary `use` does not populate the frontend macro namespace;
-- construction macros must be imported via `@use`.
-- use my_macros.alternatives;
```

## Choosing the Right Metaprogramming Tool

Flurry's full-stack design places each mechanism at a distinct point on the spectrum between semantic checking and syntactic freedom. Prefer the **highest-checked** layer that solves your problem:

| Problem to Solve | Best Tool | Operates On | Checked Before Use? | Notes |
|---|---|---|---|---|
| Parametric data structures, trait bounds, static branching, loop/tuple unrolling | Generics (`where`) + `inline if` / `inline when` / `inline for` | Types & values | Yes (full definition-site checking) | Default choice for almost all parameterized runtime code |
| Computed constants, target/mode switches, type-level logic, layout queries | `comptime fn`, `const`, `build.*`, `Type.*`, `meta.*` | Compile-time values & `Type` | Yes (unified type & stage checking) | Zero syntax ceremony; pointer-free value-ref `self` |
| Automatic trait implementations driven by fields, variants, or attributes | `^attrs.*` + structural reflection + `derive fn` | Type structure & metadata | Yes (generated `impl` passes full coherence & type checks) | Works for both standard traits and open Tier-2 protocol traits |
| Composing open runtime code fragments, DSL-to-code compilers, zero-frame helpers | CMTT (`< Γ \|- T >`, `'(...)`, `~<...>`, `quote fn`) | Typed runtime code with contexts | Yes (context, hygiene, errors, effects, `unsafe` checked pre-splice) | Strictly two-stage; single-hole loops build finite programs |
| Small, file-local repetitive declaration boilerplate | Template Macro (`define` / `$id`) | Raw token slices | Post-expansion only | File-local, define-before-use; watch for duplicate evaluation |
| Reusable syntax extensions, custom match-arm syntax, embedded DSLs | Construction Macro (`@define_macro1` / `@define_macro2`) | Typed Flurry AST / PEG parse tree | Input grammar checked pre-handler; output checked post-expansion | Cross-module via `@use`; strong IDE & diagnostic spans |
| Custom token transforms or verbatim foreign-language / raw-text blocks | Construction Macro (`^macro3` / `^macro4`) | `TokenBuffer` / raw `str` | Output checked post-expansion | Needed when input does not follow Flurry's standard syntax or lexing |

## Key Takeaways

- Semantic `comptime`, structural reflection, `derive fn`, and CMTT handle most everyday metaprogramming in Flurry; frontend macros complete the stack when surface syntax itself must be programmable.
- Template macros (`define` / `$id`) offer zero-ceremony, file-local token substitution in fixed-count, repeated-group, and named multi-token forms.
- Construction macros (`@use` + `@define_macro1`, `@define_macro2`, `^macro3`, `^macro4`) run compiled `comptime` handlers over ASTs, PEG grammars, `TokenBuffer`s, or raw source text and emit `TokenBuffer`s via `{{ ... }}` and `$expr`.
- Regardless of which macro tier produces tokens, all expanded output passes through Flurry's full parser, resolver, type checker, stage checker, and resource analyzer.

---

**Navigation:** [← 25. Typed Staged Code Construction with CMTT](25-typed-code-construction-with-cmtt.md) · [Tutorial Index](README.md) · [27. Algebraic Effects and Handlers →](27-algebraic-effects-and-handlers.md)

**Authoritative References:** [Template Macros](../docs/macro/template-macro.md) · [Construction Macros](../docs/macro/construction-macro.md) · [Compile-Time Computation](../docs/comptime/index.md) · [CMTT Overview](../docs/cmtt/index.md)
