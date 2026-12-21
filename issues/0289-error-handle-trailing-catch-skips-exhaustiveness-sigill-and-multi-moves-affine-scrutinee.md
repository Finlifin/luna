# Issue 0289: `elaborate_error_handle_expr` Early Return With Trailing `catch` Skips `E2244` Exhaustiveness (`SIGILL` Trap) and Multi-Moves Affine Error Scrutinee

- **Severity**: Sev-0 (Unhandled errors in `! { ...; catch pat => ... }` compile cleanly without `E2244` and crash with `SIGILL` at both `-O0` and `-O2`, plus spurious internal `E7402: use of moved affine local %1` on valid affine error handlers)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `52709122`. Originally: Open on `luna-s1-astra2` (`dev@f5b1ca64`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:8489-8742` (`elaborate_error_handle_expr`: early `return Ok(...)` when `before.is_some() || after.is_some()` completely bypasses error-row exhaustiveness verification and emits duplicate by-value matches over the same synthetic `scrut_loc`)

## Authoritative Specification
- `docs/algebraic-effect-and-delimited-continuation/error-handling.md`:
  - Every error member in the operand's error row MUST either be exhaustively covered by the handler arms / trailing `catch` (an unguarded irrefutable pattern) or be present in the enclosing function's error row for automatic propagation (`E2244`).
  - Valid error handlers using leading/trailing `catch` with affine/`Drop` error types must not fail with internal synthetic-local move errors (`%1`).

## Minimal Self-Contained Repros

### Repro A — Refutable Trailing `catch` Bypasses `E2244` -> Safe Runtime `SIGILL` (`w87_4c_error_handle_after_catch_skips_exhaustiveness_sigill.fl`)
```flurry
enum ErrA { A }
enum ErrB { B }

^attrs.compilation.inline_never
fn fail_b() -> ![ErrA, ErrB] i32 {
    return error ErrB.B;
}

^attrs.compilation.inline_never
fn refutable_after_catch_skips_exhaustiveness() -> i32 {
    -- `ErrB` is unhandled and `refutable_after_catch_skips_exhaustiveness` has empty error row!
    -- Trailing `catch _ if false` is refutable -> MUST fail with E2244!
    let r: i32 = fail_b() ! {
        ErrA.A => {},
        catch _ if false => 10i32,
    };
    return r;
}

fn main() -> i32 {
    return refutable_after_catch_skips_exhaustiveness();
}
```

### Repro B — Spurious Internal `E7402: use of moved affine local %1` on Valid Leading+Trailing `catch` With `Drop` Error (`w87_4f_error_handle_catch_drop_err.fl`)
```flurry
struct TrackErr { log: *i32 }
impl Drop for TrackErr {
    fn drop(*self) { self.log.*.* = self.log.*.* + 10i32; }
}
fn fail_track(log: *i32) -> !TrackErr i32 { return error TrackErr { log: log }; }
fn test_catch_e_drop_err() -> i32 {
    var log: i32 = 0i32;
    let r: i32 = fail_track(log.ref) ! {
        catch _ => {},
        TrackErr { log: p } => { p.* = p.* + 1i32; },
        catch _ => 42i32,
    };
    return log + r;
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Repro A (`w87_4c`)**:
  - **Expected**: `luna check` must reject with `E2244` (`ErrB` is not handled or declared in enclosing error row).
  - **Actual**: `check_rc=0`, **`O0=132 (SIGILL) | O2=132 (SIGILL)`** — compiles cleanly and hits an unreachable/match-failure trap at runtime!
- **Repro B (`w87_4f`)**:
  - **Expected**: Either clean observation of `TrackErr` across `before`/`arms`/`after` or a clear user-facing diagnostic.
  - **Actual**: Emits internal synthetic-local error `[E7402] use of moved affine local %1 (previously moved at e18)`.

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w87_wave27/verify_w87_soundness.py::verify_0289_error_handle_catch_skips_exhaustiveness`:
- Counterexample: `[has_trailing_catch = True, err_b_covered = False, checks_exhaustiveness_with_catch = False]` (SAT).
- Fix soundness: `checks_exhaustiveness_with_catch == True` proves `unhandled_err_reaches_runtime` UNSAT.

## Root Cause Analysis
In `compiler/fcu_elab/src/exprs.rs:8489-8742`:
1. When `before.is_some() || after.is_some()`, `elaborate_error_handle_expr` returns early at line 8737 — **completely skipping** the error-row exhaustiveness check (`E2244`) that runs at line 8800+ for ordinary `! { ... }` blocks! When `after` (`post_pat` + `post_guard`) is refutable (e.g. guarded `catch _ if cond` or non-wild pattern), any uncovered error type falls off `post_match` into a runtime `SIGILL` trap.
2. Lines 8541, 8614, 8653, and 8717 emit up to 4 separate by-value `Match` expressions against the same synthetic `scrut_loc`, causing `affine_cleanup` to report internal `E7402` on `%1` whenever a middle arm moves out of an affine error payload before `post_match` reads `scrut_loc` again.

## Recommended Fix
1. Run full error-row exhaustiveness verification (`E2244`) on the `before`/`after` branch before returning at line 8737: verify that `post` (if unguarded and irrefutable) covers all remaining error types, or else that every error in `scrut_errors` is either exhaustively covered by `post` or propagated via `push_propagate_arms` into the enclosing function's error row.
2. Lower `before` and observation-only middle arms by borrowing `scrut_loc.ref` (instead of matching `scrut_loc` by value multiple times) so only the final consuming arm / `after` moves `scrut_loc` once.
