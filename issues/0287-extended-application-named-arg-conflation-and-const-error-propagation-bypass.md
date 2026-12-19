# Issue 0287: `hir_repr` Conflates `Application` `.name = expr` with `ExtendedApplication` `{ name: expr }`, and Top-Level `const`/`static` Skips `E2241` for `!` / `?` Propagation

- **Priority**: **P0 — Urgent / Prioritize for `astra`** (author-flagged grammar & semantic corruption allowing completely illegal syntax like `const Cairo: Type = DynamicLink(.cairo_create = fn(usize) -> usize, ...)!;` to compile cleanly)
- **Severity**: Sev-0 (Language Syntax & Semantic Soundness Breach)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `52709122`. Originally: Open on `dev@b6ea094a`
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/hir_repr.rs:1520-1532, 1602-1605` (erases `hir::ExprKind::ExtendedApplication` into `OwnedExprKind::Application` and flattens brace property `name: expr` into `OwnedArg::Named`)
  - `compiler/fcu_elab/src/exprs.rs:15580-15591` (silently forwards unknown `.name = expr` named arguments from parenthesized `(...)` calls into extended variadic property collectors `...symbols: meta.Map<Symbol, Any>`)
  - `compiler/fcu_elab/src/executor.rs:614-625, 714-760` (top-level `const` and `static` initializers leave `elab.expected_return_ty = None`)
  - `compiler/fcu_elab/src/exprs.rs:2904-2961, 3071-3104, 9181-9191` (`ErrorPropagate` `!`, `OptionPropagate` `?`, and `ErrorHandle` residual propagation skip all `E2241` checks whenever `elab.expected_return_ty` is `None`)

## Authoritative Specification

1. **`docs/functions/parameters.md` (§语法 & §显式命名供应, lines 11–56)**:
   - Parenthesized named arguments (`named_arg -> .id = expr`) ONLY bind declared parameters (`optional`, `implicit`, or supplying the entire collected package for a variadic/extended-variadic parameter such as `.symbols = map_value`). Unknown parameter names MUST be rejected statically ("未知名字不能默默创建参数").
   - Extended variadic property collection MUST use brace extended-application syntax (`extended_application -> expr { (property | extend_arg | expr)* }` where `property -> id : expr`), e.g. `DynamicLink { cairo_create: fn(usize) -> usize, ... }`.
   - Line 56 explicitly forbids conflating the two syntaxes: "命名实参中的点和等号，与属性中的冒号承担不同工作。直接提供一个属性包，也使用 `.name = expr`；字段数恰好为一时同样如此。"
2. **`docs/algebraic-effect-and-delimited-continuation/error-handling.md` (line 28) & `docs/type/qualified-types/optional-type.md`**:
   - Postfix `!` (`ErrorPropagate`) and `?` (`OptionPropagate`) propagate failures/nulls out of the **current valid return boundary** (`-> !E T` / `-> ?T`).
   - Top-level `const` and `static` initializers (and any context with no enclosing fallible/optional return boundary) have NO error/optional propagation target: bare `!`, `?`, or non-exhaustive `! { ... }` MUST be rejected with `E2241`. Errors in `const` initializers (such as `DynamicLink`'s `!LinkErr Type`) must be explicitly eliminated via `match` or exhaustive `! { ... }`.

## Minimal Self-Contained Repros (MUST ALL BE REJECTED)

### Repro A — Author-Reported Illegal `DynamicLink(.sym = fn(...))!;` in Top-Level `const`

```flurry
use std.ffi.c.DynamicLink;

-- ILLEGAL ON TWO INDEPENDENT COUNTS:
-- 1. `(...)` with `.cairo_create = ...` uses named-arg syntax for an unknown param
--    instead of extended-application brace syntax `DynamicLink { cairo_create: ... }`.
-- 2. Trailing `!` propagates `!LinkErr` in a top-level `const` with no error return boundary.
const Cairo: Type =
    DynamicLink(
        .cairo_create = fn(usize) -> usize,
        .cairo_destroy = fn(usize) -> void,
    )!;

fn main() -> i32 {
    return 0;
}
```

### Repro B — Unknown `.typo = ...` Silently Swallowed into Extended Variadic Collector

```flurry
pure comptime fn accept_props(
    .flag: bool = false,
    ...props: meta.Map<Symbol, Any>,
) -> usize {
    return props.len();
}

-- `.flga = true` is a typo for `.flag = true` inside parenthesized `(...)`;
-- MUST be rejected as unknown named parameter `.flga`, NOT silently added to `props`!
const N: usize = accept_props(.flga = true);

fn main() -> i32 {
    return 0;
}
```

### Repro C — Top-Level `const` / `static` Accepts Bare `!` and `?` Propagation (and Unhandled `! { ... }`)

```flurry
enum DemoErr { Bad, }

pure comptime fn fallible(ok: bool) -> !DemoErr i32 {
    if ok { return 42; }
    return error DemoErr.Bad;
}

pure comptime fn maybe(ok: bool) -> ?i32 {
    if ok { return 42; }
    return null;
}

-- Both MUST fail `luna check` with E2241 (no enclosing fallible/optional return boundary)!
const A: i32 = fallible(true)!;
const B: i32 = maybe(true)?;

fn main() -> i32 {
    return A + B;
}
```

## Root Cause Analysis

1. **Syntax Erasure in `compiler/fcu_elab/src/hir_repr.rs:1520-1532, 1602-1605`**:
   - `hir::ExprKind::Application(callee, args)` and `hir::ExprKind::ExtendedApplication(callee, args)` are collapsed into the single variant `OwnedExprKind::Application(callee, args)`.
   - Both `.id = expr` (named argument in `(...)`) and `id: expr` (property in `{...}`) are lowered to `OwnedArg::Named(name, expr)` (verify `hir::common::Arg` / `ast_lowering` as well to ensure `Property` vs `Named` stays distinct from HIR onward).
   - Downstream in `compiler/fcu_elab/src/exprs.rs:15580-15591`, because the two forms are indistinguishable, `ext_named_args` scoops up **every** `OwnedArg::Named` whose name does not match a non-variadic parameter and feeds it into the `ExtendedVariadicCollector` (`...symbols: meta.Map<Symbol, Any>`), instead of rejecting unknown `.name = expr` in `(...)` calls.
2. **Missing Return-Boundary Enforcement when `expected_return_ty == None`**:
   - `compiler/fcu_elab/src/executor.rs:614-625` (top-level `const`) and `executor.rs:714-760` (top-level `static`) instantiate `UnitElab::new(...)` with `expected_return_ty: None`.
   - `OwnedExprKind::ErrorPropagate` (`exprs.rs:2941`), `OwnedExprKind::OptionPropagate` (`exprs.rs:3080`), and `ErrorHandle` residual checking (`exprs.rs:9184`) all guard their `E2241` check behind `if let Some(raw_ret) = elab.expected_return_ty { ... }`, silently allowing `!` and `?` whenever `expected_return_ty` is `None` (no enclosing return boundary!).

## Existing Repository Call Sites Relying on This Bug (Must Be Migrated Together)

When fixing the compiler, update these 4 existing call sites to valid Flurry syntax (`DynamicLink { sym: fn(...) -> ..., ... } match { t! => t, error _ => ... }` as in `compiler/luna/tests/fcu_contract_parity_e2e.rs:3543-3549`):
- `compiler/luna/tests/fcu_synth_isolation_e2e.rs:68-90`
- `packages/silver_text/src/atlas.fl:17-25`
- `packages/silver_desktop/src/lib.fl:155`
- `tmp/silver_term/src/ft_font.fl:28` (note: untracked/local demo under `tmp/`)

## Recommended Fix

1. **Preserve `ExtendedApplication` and property entries (`id: expr`) separately from `Application` named arguments (`.id = expr`)** across `hir`, `hir_repr.rs` (`OwnedExprKind::ExtendedApplication` / `OwnedArg::Property` vs `OwnedArg::Named`), and `fcu_elab/src/exprs.rs`:
   - In `Application(...)`, `.name = expr` may ONLY bind declared named/optional/implicit parameters or directly supply the whole value of a variadic parameter (`.symbols = map_val`); any unknown `.name = expr` MUST emit a compile-time error.
   - Only `ExtendedApplication { ... }` property entries (`name: expr`) feed `ExtendedVariadicCollector`.
   - Ensure `...expr` and chained `f(...) { ... }` (like `StaticLink("m") { sin: fn(f64) -> f64 }`) continue to work per `docs/functions/parameters.md`.
2. **Reject `!`, `?`, and residual unhandled errors whenever there is no valid enclosing return boundary**:
   - In `OwnedExprKind::ErrorPropagate` (`exprs.rs:2941`), `OwnedExprKind::OptionPropagate` (`exprs.rs:3080`), and `ErrorHandle` residual validation (`exprs.rs:9184`), treat `elab.expected_return_ty == None` (such as top-level `const` / `static` initializers or expressions outside a fallible/optional function body) as **having NO valid error/optional return boundary** and emit `E2241` instead of skipping the check.
   - Check unannotated closures carefully so closure return-type inference still works when appropriate without allowing propagation out of `const`/`static` or non-fallible functions.
3. **Add positive and negative regression tests** verifying:
   - `DynamicLink(.foo = fn(...) -> ...)` is rejected (unknown named argument in parenthesized call).
   - `const T: Type = DynamicLink { foo: fn(...) -> ... }!;`, `const A: i32 = fallible(true)!;`, and `const B: i32 = maybe(true)?;` are rejected with `E2241`.
   - `const T: Type = DynamicLink { foo: fn(...) -> ... } match { t! => t, error _ => c.void };` and `StaticLink("m") { sin: fn(f64) -> f64 } match { ... }` continue to pass.
