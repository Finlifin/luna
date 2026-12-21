# Issue 0267: `flow_behavior` `LetPattern` Omits `walk_pattern_exprs` and Leaks Post-Guard `ArithEnv` into Unexecuted-Guard `else` Paths (Eliding `assumes` & Checked Arithmetic)

- **Severity**: Sev-0 (Stale / unsound `ArithEnv` in `flow_behavior` silently eliding `assumes` and `assumes false`, plus bonus LLVM IR verifier crash on diverging `LetPattern` guards)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `cf62e913`, `b0b934dc`. Originally: Open on `luna-s1-astra2` (`dev@f5b1ca64`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/flow_behavior.rs:3417-3432` (`ExprView::LetPattern`: omits `walk_pattern_exprs(env, pattern)` and clones `oth_env` *after* running `guard` on `env` without joining pre-guard `env`)
  - Bonus codegen bug: `compiler/fcu_iir/src/llvm_emit.rs:5534-5559` (`IirInstView::LetPattern` emits `build_cond_br(gv, ...)` without checking `if !ctx.terminated` after `emit_inst(ctx, guard)`)

## Authoritative Specification
- `docs/resource-management/contracts-and-verification.md` & `docs/control-flow/pattern-matching/index.md`:
  - `assumes cond;` may only be elided when `cond` is soundly proved true on *every* reachable execution path.
  - Mutations performed inside embedded pattern expressions (`PatView::Then` / `PatView::Guard`) must update `ArithEnv`.
  - In `let pat if guard = expr else { ... }`, `else` is reachable on *both* (a) pattern mismatch (where `guard` **never executed**, so `env` is the pre-guard state) and (b) guard failure (where `guard` executed and returned `false`); `oth_env` must be the sound join of both paths.

## Minimal Self-Contained Repros

### Repro A — `assumes` and `assumes false` Elided via Both Missing `walk_pattern_exprs` and Unexecuted-Guard `else` (`w82_4c_let_pattern_flow_behavior_elision.fl`)
```flurry
enum One {
    a(u64),
    b,
}

fn elide_via_then_in_let() -> i32 {
    var x: i64 = 1i64;
    let _ and do { x = 100i64; true } is _ = 1u64;
    -- At runtime `x == 100`, yet `flow_behavior` skipped `PatView::Then` and still assumes `x == 1`!
    assumes x == 1i64;
    if x == 100i64 {
        assumes false;
        return 20;
    }
    return 1;
}

fn elide_via_unexecuted_guard_in_else(e: One) -> i32 {
    var x: i64 = 0i64;
    let One.a(_) if do { x = 1i64; false } = e else {
        -- When `e == One.b`, the guard NEVER executed (`x == 0`), yet `oth_env` assumes `x == 1`!
        assumes x == 1i64;
        if x == 0i64 {
            assumes false;
            return 22;
        }
        return 1;
    };
    return 2;
}

fn main() -> i32 {
    let a = elide_via_then_in_let();
    let b = elide_via_unexecuted_guard_in_else(One.b);
    return a + b;
}
```

### Repro B (Bonus LLVM Verifier Crash) — Diverging `LetPattern` Guard (`w82_4b`)
```flurry
enum One { a(u64), b }

fn elide_via_diverging_guard(e: One) -> i32 {
    let One.a(_) if do { return 99; } = e else {
        assumes false;
        return 42;
    };
    return 2;
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Repro A (`w82_4c`)**:
  - Expected: runtime trap (exit `132`) on `assumes x == 1i64` in both `elide_via_then_in_let` and `elide_via_unexecuted_guard_in_else`.
  - Actual: `luna check` exits `0`; compiled binary elides *all four* `assumes` checks (`assumes x == 1i64` and `assumes false` in both functions) and exits **`O0=42 | O2=42`**!
- **Repro B (`w82_4b`)**:
  - Expected: compiles cleanly and traps on `assumes false` when called with `One.b`.
  - Actual: `luna check` exits `0` (while `oth_env` is marked `unreachable`!), and `luna build` aborts with LLVM IR verification error:
    `LLVM module verification failed (pre-opt): Terminator found in the middle of a basic block! Branch condition is not 'i1' type! br {} undef, label %letpat_ok_1, label %letpat_fail_0`.

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w82_wave22/verify_w82_soundness.py::verify_0267_flow_behavior_let_pattern_pattern_and_guard`:
- 0267-A counterexample: `[x_static = 1, x_runtime = 100]` (missing `walk_pattern_exprs`).
- 0267-B counterexample: `[pat_matched = False, x_before = 0, x_after_guard = 1, x_runtime_in_else = 0, x_static_in_else = 1]` (post-guard env leaked onto pattern-mismatch path).

## Root Cause Analysis
1. In `compiler/fcu_verify/src/flow_behavior.rs:3417-3432`:
   ```rust
   ExprView::LetPattern { value, guard, otherwise, .. } => {
       self.walk_expr(env, value);
       if guard.is_some() {
           self.walk_expr(env, guard);
       }
       if otherwise.is_some() {
           let mut oth_env = env.clone();
           self.walk_expr(&mut oth_env, otherwise);
       }
       WalkResult::empty()
   }
   ```
   - `pattern` is completely ignored (`..`): `walk_pattern_exprs(env, pattern)` is never called, leaving `ArithEnv` oblivious to any mutation/call inside `PatView::Then` or nested `PatView::Guard`.
   - `oth_env` is cloned *after* `walk_expr(env, guard)` without saving and joining the pre-pattern/pre-guard `env`. Whenever `pattern` is refutable and fails to match (`One.b`), `guard` never executes at runtime, yet `oth_env` inherits every mutation, assignment, and `unreachable` mark produced by `guard`!
   - Conversely, if `guard` is constant `false` (or pure), `env` after `LetPattern` isn't refined with `guard == true` (minor), and if `otherwise` doesn't diverge (cf. `0256`), `oth_env` isn't joined back into `env`.
2. In `compiler/fcu_iir/src/llvm_emit.rs:5534-5559`, `let gv = self.emit_inst(ctx, guard)?;` is followed unconditionally by `self.sink.build_cond_br(gv, ...)` without checking `if !ctx.terminated`.

## Recommended Fix
1. In `compiler/fcu_verify/src/flow_behavior.rs:3417-3432`:
   - Save `pre_pat_env = env.clone()` right after `self.walk_expr(env, value)`.
   - Call `self.walk_pattern_exprs(env, pattern)` if `pattern_has_embedded_expr(self.body, pattern)`.
   - If `guard.is_some()`, walk `guard` on `env` (capturing `guard_false_env` refined with `guard == false`, and refining `env` with `guard == true`).
   - Build `oth_env` by joining `pre_pat_env` (when `pattern` is refutable) with `guard_false_env` (when `guard` or embedded pattern exprs exist), then walk `otherwise` on `oth_env` (and join back into `env` if `!oth_env.is_unreachable()`).
2. In `compiler/fcu_iir/src/llvm_emit.rs:5535`, guard `build_cond_br` with `if !ctx.terminated` (mirroring `Match` at line `6250`).
