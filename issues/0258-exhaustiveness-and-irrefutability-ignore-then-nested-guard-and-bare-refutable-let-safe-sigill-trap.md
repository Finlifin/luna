# Issue 0258: Exhaustiveness & Irrefutability Checking Ignore `PatView::Then`, Nested `PatView::Guard`, and Bare Refutable `let` Without `else`, Causing 100%-Safe Runtime `SIGILL` Traps

- **Severity**: Sev-0 (Type/exhaustiveness soundness hole causing 100%-safe `llvm.trap` / `SIGILL` crashes and false `W2302` unreachable-arm diagnostics on live fallback arms)
- **Status**: Resolved (`swarm/fix-elab`: `OwnedPatternKind::Then` only preserves `e1.pa_pat` when `e2` is provably irrefutable via `pattern_automata`; `OwnedPatternKind::Guard` emits an opaque predicate `PaPattern::Case`; bare `let`/`var` without `else` enforces pattern irrefutability and rejects `if` guards with `E2301`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/patterns.rs:2540-2546` (`OwnedPatternKind::Then` returns `e1.pa_pat`, discarding refutability of `p2`)
  - `compiler/fcu_elab/src/patterns.rs:2908-2921` (`OwnedPatternKind::Guard` returns `inner.pa_pat`, discarding `guard_expr`)
  - `compiler/fcu_elab/src/exprs.rs:1772-1807` (`OwnedExprKind::Let` without `else` never checks pattern irrefutability)

## Authoritative Specification
- `docs/control-flow/pattern-matching/index.md:60-66, 780, 796`:
  > 当模式**可能失败**（可反驳）时，可在末尾接 `else` 块……不可反驳的模式（如单纯标识符、穷尽的元组拆开）不必写 `else`。
  > 5. `let` / `var`：复用同一模式检查器；可反驳模式的 `else` 须检查发散。
- `match` expressions must be statically exhaustive (`E2301`); a match arm with a refutable subpattern (`pat and expr is refutable_pat` or nested `pat if cond`) cannot statically cover the domain of its outer pattern.

## Minimal Self-Contained Repros

### Repro A — `PatView::Then` Exhaustiveness Bypass (`w79_16c_then_exhaustiveness_trap.fl`)
```flurry
enum One { a(u64), b }

fn non_exhaustive_then(e: One) -> i32 {
    return e match {
        One.a(_) and false is true => 1,
        One.b => 2,
    };
}

fn main() -> i32 {
    return non_exhaustive_then(One.a(7u64));
}
```

### Repro B — Nested Inline `PatView::Guard` Exhaustiveness Bypass (`w79_16h_nested_guard_exhaustiveness_trap.fl`)
```flurry
enum One { a(u64), b }

fn nested_guard_exhaustiveness_bypass(e: One) -> i32 {
    return e match {
        One.a(_ if false) => 1,
        One.b => 2,
    };
}

fn main() -> i32 {
    return nested_guard_exhaustiveness_bypass(One.a(7u64));
}
```

### Repro C — Bare Refutable `let` Without `else` (`w79_16g_refutable_let_no_else.fl` & `w79_16e_let_refutable_then_trap.fl`)
```flurry
enum One { a(u64), b }

fn refutable_let_no_else() -> u64 {
    let e = One.b;
    let One.a(x) = e;
    return x;
}

fn main() -> i32 {
    return refutable_let_no_else().as(i32);
}
```
```flurry
fn let_refutable_then() -> i32 {
    let _ and false is true = 1;
    return 42;
}
```

## Exact Expected vs Actual
- **Expected**: All four repros must be rejected at compile time (`E2301` non-exhaustive match for Repros A & B; refutable `let` requires `else` for Repro C). Adding a `_ => ...` fallback after Repro A/B must NOT emit `[W2302] unreachable match arm`.
- **Actual** (on `luna-s1-astra1` `dev@652734f3`):
  - Repro A (`w79_16c`): `check_rc=0`, **`O0=132 (Illegal instruction / SIGILL) | O2=132 (SIGILL)`**! (Adding `_ => ...` even triggers false `[W2302] Warning: unreachable match arm #1`!)
  - Repro B (`w79_16h`): `check_rc=0`, **`O0=132 (SIGILL) | O2=132 (SIGILL)`**!
  - Repro C (`w79_16g` & `w79_16e`): `check_rc=0`, **`O0=132 (SIGILL) | O2=132 (SIGILL)`**! (Both bare `let One.a(x) = e;` and `let _ and false is true = 1;` compile cleanly and trap at runtime via `llvm_emit.rs:5581` `build_trap()`!)

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w79_wave19/verify_w79_soundness.py::verify_0258_exhaustiveness_and_refutable_let`:
- Counterexample: `[tag = 0]` (`One.a(_)`) satisfies `compiler_thinks_exhaustive` while hitting `runtime_hits_trap`.

## Root Cause Analysis
1. `compiler/fcu_elab/src/patterns.rs:2540-2546`: `OwnedPatternKind::Then(p1, expr_id, p2)` constructs `ElabPattern::approx(pat_ir, e1.pa_pat)`, completely ignoring `e2`! When `e2` is refutable (e.g., `false is true` or `Two.a(x)`), the pattern automaton still thinks the arm covers all values matching `e1.pa_pat`.
2. `compiler/fcu_elab/src/patterns.rs:2908-2921`: `OwnedPatternKind::Guard(inner_id, guard_expr)` constructs `ElabPattern::approx(pat_guard, inner.pa_pat)`, completely ignoring `guard_expr`! While top-level `arm.guard` is filtered out of exhaustiveness coverage, nested `PatView::Guard` inside a variant/tuple/struct pattern (`One.a(_ if false)`) bypasses that filter and falsely claims full coverage of `One.a(_)`.
3. `compiler/fcu_elab/src/exprs.rs:1772-1807`: `OwnedExprKind::Let` elaborates `decl.pat` and emits `LetPattern` without checking that `el_pat` is irrefutable whenever `decl.otherwise.is_none()` (and `decl.guard.is_none()`).

## Recommended Fix
1. In `compiler/fcu_elab/src/patterns.rs`:
   - For `OwnedPatternKind::Then`: only preserve `e1.pa_pat` coverage if `e2` is provably irrefutable (and has no nested guards/refutable `Then`); otherwise wrap/replace with an opaque predicate `PaPattern::Case { is_predicate: true, .. }` so exhaustiveness never assumes coverage.
   - For `OwnedPatternKind::Guard`: treat any guarded subpattern as non-covering (`PaPattern::Case { is_predicate: true, .. }` unless proven tautological by the guard analyzer) so nested guards cannot forge exhaustiveness.
2. In `compiler/fcu_elab/src/exprs.rs:1772-1807`: run the pattern exhaustiveness/irrefutability checker on `el_pat` (and reject `decl.guard.is_some()`) whenever `decl.otherwise.is_none()`, emitting a clear compile error requiring an `else` block.
