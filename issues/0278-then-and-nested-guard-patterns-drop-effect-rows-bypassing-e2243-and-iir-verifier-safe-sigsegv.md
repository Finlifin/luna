# Issue 0278: `OwnedPatternKind::Then` and `OwnedPatternKind::Guard` Drop Effect Rows, Bypassing Both `E2243` and `fcu_iir::verify` (`unverified-effect-obligation`) — Safe Unhandled-Effect `SIGSEGV`

- **Severity**: Sev-0 (Complete soundness bypass of Flurry's algebraic effect system: any function with an empty effect row `()` can invoke arbitrary undeclared, unhandled effects inside `PatView::Then` or nested `PatView::Guard`, passing BOTH `luna check` and `fcu_iir::verify` and crashing at runtime with `SIGSEGV`)
- **Status**: Resolved — `fcu_elab` effect-row checking and pattern effect collection (`E2243` + `collect_body_unhandled_effects`) and `fcu_iir/src/verify.rs::walk_scopes` `PatView::Then`/`PatView::Guard` traversal (`cac142b4`) both landed on `dev`.
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/patterns.rs:2540-2546` (`OwnedPatternKind::Then`: elaborates `expr_id` without checking `check_effect_ops_allowed` or propagating `TermData::Computation` effects into the enclosing expression)
  - `compiler/fcu_elab/src/patterns.rs:2908-2921` (`OwnedPatternKind::Guard`: elaborates `guard_expr` and discards the returned type `_`, omitting `check_effect_ops_allowed` and effect propagation)
  - `compiler/fcu_iir/src/verify.rs:2046-2064, 2195-2245` (`walk_scopes` omits embedded pattern expressions `PatView::Then` / `PatView::Guard` in `Match`, `ErrorElim`, `LetPattern`, and `EffectHandle`, missing `UnverifiedEffectObligation` and `InvalidLoopTarget`)

## Authoritative Specification
- `docs/algebraic-effect-and-delimited-continuation/index.md` & `docs/control-flow/pattern-matching/index.md`:
  - Every algebraic effect performed during evaluation — including inside pattern guards (`(p if cond)`) and computed `and expr is pat` patterns — MUST either be handled by an enclosing `# { ... }` handler or declared in the enclosing function's `#EffectRow` (`E2243`).
  - `docs/compilation/iir-and-codegen.md`: `fcu_iir::verify_iir_unit` MUST reject any `EffectRequest` neither handled by an enclosing `EffectHandle` nor declared in `unit.effect_row`.

## Minimal Self-Contained Repros

### Repro A — `PatView::Then` in `match` Performs Undeclared Effect -> `SIGSEGV` (`w84_9_effect_and_error_row_lost_in_then_pattern.fl`)
```flurry
effect ping() -> i32;

^attrs.compilation.inline_never
fn supposedly_pure() -> i32 {
    let r: i32 = 1i32 match {
        _ and do { let x = ping(); x > 0i32 } is _ => 42i32,
    };
    return r;
}

fn main() -> i32 {
    return supposedly_pure();
}
```

### Repro B — Nested `PatView::Guard` and `let` `PatView::Then` Both Bypass `E2243` AND `fcu_iir::verify` -> `SIGSEGV` (`w84_9d_nested_guard_and_let_then_sigsegv.fl`)
```flurry
effect ping() -> i32;

^attrs.compilation.inline_never
fn undeclared_via_nested_tuple_guard() -> i32 {
    let pair = (1i32, 2i32);
    let r: i32 = pair match {
        (1i32, _ if do { let _ = ping(); true }) => 42i32,
        _ => 1i32,
    };
    return r;
}

^attrs.compilation.inline_never
fn undeclared_via_let_then() -> i32 {
    let _ and do { let _ = ping(); true } is _ = 1i32;
    return 42i32;
}

fn main() -> i32 {
    let a = undeclared_via_nested_tuple_guard();
    let b = undeclared_via_let_then();
    return a + b;
}
```

### Repro C — Top-Level `(_ if ...)` Bypasses `E2243` at `luna check`, Then Crashes `fcu_iir` Verifier at Build Time (`w84_9c`)
When the guard is at top level (`(_ if do { let _ = ping(); true }) => 42i32`), `luna check` still passes with `check_rc=0` (no `E2243`), and `luna build` fails with an internal verifier error:
`(iir-error unverified-effect-obligation (inst 1) "effect operation DeclId(18072) is neither handled by an enclosing EffectHandle nor declared in unit.effect_row")`.

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Expected**: `luna check` MUST reject `ping()` in Repros A, B, and C with `[E2243] unhandled effect 'ping': enclosing function does not declare '#ping' in its effect row`.
- **Actual**:
  - Repro A (`w84_9`): `check_rc=0`, `build_o0=0`, `build_o2=0`, **`O0=139 (SIGSEGV) | O2=232`**!
  - Repro B (`w84_9d`): `check_rc=0`, `build_o0=0`, `build_o2=0`, **`O0=139 (SIGSEGV) | O2=232`**!
  - Repro C (`w84_9c`): `check_rc=0` (missing `E2243`), then internal IIR verifier abort at build time.

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w84_wave24/verify_w84_soundness.py::verify_0278_pattern_effect_row_and_iir_verify`:
- Counterexample: `[effect_performed_in_pat = True, effect_declared_or_handled = False, elab_checks_pat_effects = False, iir_verify_walks_pat_exprs = False]` (SAT).
- Fix soundness: enforcing pattern effect checking in `fcu_elab` and walking pattern expressions in `fcu_iir::verify` proves unhandled-effect codegen UNSAT.

## Root Cause Analysis
1. In `compiler/fcu_elab/src/patterns.rs:2540-2546` (`OwnedPatternKind::Then`) and `2908-2921` (`OwnedPatternKind::Guard`):
   - `elaborate_expr` returns a `TermData::Computation { effects, result }` type when `expr_id` / `guard_expr` performs effects.
   - `Then` passes `next_ty` directly into `p2` (which matches `_` without ever calling `check_effect_ops_allowed` or merging `effects` into the enclosing `match`/`let` expression's effect row!).
   - `Guard` discards the returned type completely (`let (g_expr, _) = elaborate_expr(...)`), never checking `check_effect_ops_allowed` or merging `effects` into the enclosing expression's effect row.
   - This also breaks legitimate handled code: `do { 1 match { _ and do { ping(); true } is _ => 42 } }# { ping() => resume(1) }` is falsely rejected with `E2240: effect handler requires an effectful computation operand, found i32`!
2. In `compiler/fcu_iir/src/verify.rs:2046-2064, 2195-2245`:
   - `walk_scopes` walks `arm.guard` and `arm.body` (and `direct_child_insts` for `LetPattern` walks only `value`, `guard`, `otherwise`), never descending into `PatView::Then { value }` or `PatView::Guard { condition }` inside `arm.pattern` / `LetPattern.pattern`. Thus the last-line IIR verifier fails to catch the unhandled `EffectRequest` whenever it stays inside `PatternStore`.

## Recommended Fix
1. In `fcu_elab/src/patterns.rs`, unwrap `TermData::Computation { effects, result }` from `elaborate_expr` in both `OwnedPatternKind::Then` and `OwnedPatternKind::Guard`: call `check_effect_ops_allowed` (emitting `E2243` when undeclared/unhandled), accumulate those effects onto `ElabPattern` (or `UnitElab`), and merge them into the enclosing `Match` / `LetPattern` / `EffectHandle` computation effect row; match `p2` against the unwrapped `result` type.
2. In `fcu_iir/src/verify.rs::walk_scopes`, add a recursive `walk_pattern_scopes(pat, ...)` helper covering `PatView::Then { value }` and `PatView::Guard { condition }` and call it for `Match`, `ErrorElim`, `LetPattern`, and `EffectHandle` arm patterns.
