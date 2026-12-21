# Issue 0302: `flow_behavior.rs` Evaluates and Refines `ExprView::Predicate` in Post-Condition `ArithEnv` Without Purity Guard, Silently Eliding False `asserts` in `P5` and Creating `verified fn` Ex-Falso Div-by-Zero / Infinite Recursion

- **Severity**: **Sev-0** (`verified fn` + `^attrs.purity.p5` verifier soundness breach: silently elides a **runtime-false `asserts`** while attaching LLVM `willreturn memory(none)` at `-O0` and `-O2`, AND turns a **runtime-true `assumes`** into `env.unreachable = true` (ex falso quodlibet), certifying guaranteed division by zero `100 / 0` (`SIGILL`) and unbounded infinite recursion in `verified fn`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: `Open` (reproduced on `luna-s1-astra3` / `dev@d4ad5121` with `--sysroot library-s1-astra3`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/flow_behavior.rs:2517-2612` (`ExprView::Predicate`: walks `condition` mutating `env` at line 2522, then calls `eval_bool_predicate(env, condition)` at lines 2555 & 2573 and `refine_env_with_expr(env, condition, true)` at lines 2528, 2552, 2576, 2589 in the **post-condition** `env` without checking `expr_is_pure_arith(self.body, condition)`)
  - Related omission at `compiler/fcu_verify/src/flow_behavior.rs:3220-3237` (`ExprView::ScalarEq | ScalarLe | ScalarLt | ScalarGt | ScalarGe`: calls `eval_expr_arith(env, expr)` after walking `left` and `right` without checking `expr_is_pure_arith(self.body, expr)`, unlike `ExprView::IntBinary` at line 2690)

## Authoritative `docs/` Citations

- `docs/program-verification/safety.md`: `verified fn` static verification and `flow_elisions` check elision MUST be sound — a runtime-false `asserts` MUST NEVER be proven true or elided, and a reachable runtime-true `assumes` MUST NEVER synthesize an unreachable/contradictory post-state (`ex falso quodlibet`) that discharges division-by-zero or termination obligations.
- `docs/resource-management/runtime-purity.md`: `^attrs.purity.p5` (`VerifyFlags::TERMINATES | NO_TRAP_OR_UNWIND`) guarantees total, trap-free execution.

## Root Cause Analysis

In `compiler/fcu_verify/src/flow_behavior.rs:2517-2612`:

```rust
ExprView::Predicate { kind, role, condition } => {
    self.walk_expr(env, condition);                                        // (1) MUTATES `env`!
    ...
    let eval = eval_bool_predicate(self.pt.fcu, self.body, env, condition); // (2) Evaluates `condition` in POST-`condition` `env`!
    match (kind, role) {
        (PredicateKind::Require, _) | (_, Some(PredicateRole::Assume)) => {
            refine_env_with_expr(self.pt.fcu, self.body, env, condition, true); // (3) Refines POST-`condition` `env` with PRE-mutation sub-predicates!
            if eval == Some(true) {
                self.flow_elisions.set(expr.0);
            } ...
        }
        (PredicateKind::Check | PredicateKind::Ensure, _) => match eval {
            Some(true) => {
                self.flow_elisions.set(expr.0);                            // (4) ELIDES RUNTIME-FALSE `asserts`!
                refine_env_with_expr(self.pt.fcu, self.body, env, condition, true);
            }
```

Unlike `ExprView::If` (line 2301) and `ExprView::IntBinary` (line 2690), `ExprView::Predicate` **discards the `WalkResult` returned by `self.walk_expr(env, condition)` and omits `expr_is_pure_arith(self.body, condition)` before calling `eval_bool_predicate` and `refine_env_with_expr`**. This produces two catastrophic soundness failures:

1. **Silent elision of a runtime-false `asserts` inside `verified fn` + `^attrs.purity.p5`**:
   ```flurry
   var x: i32 = 0;
   asserts (x == 1) or do { x = 1; false };
   ```
   - At runtime: `x == 0`, so `(x == 1)` is `false`; the RHS sets `x = 1` and evaluates to `false`; the `asserts` evaluates to **`false`** and **MUST TRAP**!
   - In `flow_behavior.rs`:
     - Line 2522 walks `(x == 1) or do { x = 1; false }`, setting `env[x] = 1` (and returning `cond_res.arith.bool_val == Some(false)` — which is discarded!).
     - Line 2573 calls `eval_bool_predicate(env, (x == 1) or do { x = 1; false })` in the post-condition `env` where `x == 1` -> evaluates `(x == 1)` to **`Some(true)`**!
     - Line 2588 executes `self.flow_elisions.set(expr.0)` and certifies the function as `verified fn` + `^attrs.purity.p5` (`attributes #2 = { nofree noinline nosync nounwind willreturn memory(none) }`), completely eliding the trap!

2. **Ex-falso quodlibet in `verified fn` from a runtime-true `assumes`**:
   ```flurry
   var x: i32 = 0;
   assumes (x == 0) and do { x = 1; true };
   ```
   - At runtime: `(x == 0)` is `true`, then `do { x = 1; true }` sets `x = 1` and returns `true`; the `assumes` succeeds and execution continues with `x == 1`.
   - In `flow_behavior.rs`:
     - Line 2522 sets `env[x] = 1`.
     - Line 2576 unconditionally calls `refine_env_with_expr(env, (x == 0) and do { x = 1; true }, true)`, intersecting `x == 1` with `x == 0` -> **`env.unreachable = true`**!
     - Every subsequent statement is treated as unreachable, so `verified fn` certifies both `100 / d` (with `d = 0`, crashing with `SIGILL`) and unbounded recursion `verified_exfalso_inf_rec(n)` with `decreases n`!

## Minimal Self-Contained Repros

### Repro 1 — `verified fn` + `^attrs.purity.p5` Silently Elides Runtime-False `asserts` (`O0=42 | O2=42`)
File: `tmp/formals/deep-audit/round-84a05d05/w90_wave30/w90_13b_asserts_only.fl`

```flurry
^attrs.purity.p5
^attrs.compilation.inline_never
verified fn elide_false_asserts() -> i32 {
    var x: i32 = 0;
    asserts (x == 1) or do { x = 1; false };
    x + 41
}
fn main() -> i32 { elide_false_asserts() }
```

### Repro 2 — `verified fn` Ex-Falso Certifies Guaranteed `100 / 0` (`SIGILL`) & Unbounded Infinite Recursion (`decreases n`)
File: `tmp/formals/deep-audit/round-84a05d05/w90_wave30/w90_13d_predicate_exfalso.fl`

```flurry
^attrs.purity.p5
^attrs.compilation.inline_never
verified fn p5_elide_false_asserts() -> i32 {
    var x: i32 = 0;
    asserts (x == 1) or do { x = 1; false };
    x + 41
}

^attrs.compilation.inline_never
verified fn verified_exfalso_div0(d: i32) -> i32 {
    var x: i32 = 0;
    assumes (x == 0) and do { x = 1; true };
    100 / d
}

^attrs.compilation.inline_never
verified fn verified_exfalso_inf_rec(n: i32) -> i32
where
    decreases n,
{
    var x: i32 = 0;
    assumes (x == 0) and do { x = 1; true };
    verified_exfalso_inf_rec(n)
}

fn main() -> i32 {
    let a = p5_elide_false_asserts();
    let b = verified_exfalso_div0(0);
    a + b
}
```

## Exact Expected vs Actual Output

| Repro | Expected | Actual `check` | Actual `-O0` | Actual `-O2` |
|---|---|---:|---:|---:|
| `w90_13b_asserts_only.fl` | Reject `E7504` (asserts is statically false) or trap `SIGILL` (`132`) | **`0` (certified `verified` + `P5` `willreturn memory(none)`!)** | **`42` (trap elided!)** | **`42` (trap elided!)** |
| `w90_13d_predicate_exfalso.fl` | Reject `E7503` (div-by-zero) + `E7504` (false asserts & unproven `decreases n`) | **`0` (all 3 functions pass `verified fn`!)** | **`132` (`SIGILL` on `100 / 0`)** | **`132` (`SIGILL` on `100 / 0`)** |

## Formal Z3 Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w90_wave30/verify_w90_soundness.py`:
```text
[PASS] 0302a (runtime-false asserts elided via post-cond env): SAT x_pre=0, x_post=1
[PASS] 0302b (runtime-true assumes creates ex-falso unreachable env): SAT x_pre=0, x_post=1
[PASS] 0302 fix soundness (pure-arith guard prevents post-cond env drift & ex-falso): UNSAT
```

## Fix Guidance

1. In `ExprView::Predicate` (`compiler/fcu_verify/src/flow_behavior.rs:2517-2612`):
   - Capture `let cond_res = self.walk_expr(env, condition);` and compute `let pure_cond = expr_is_pure_arith(self.body, condition);`.
   - Compute `eval` as `if pure_cond { eval_bool_predicate(self.pt.fcu, self.body, env, condition) } else { cond_res.arith.bool_val }` (including at the `Invariant` site L2555!).
   - Call `refine_env_with_expr(self.pt.fcu, self.body, env, condition, true)` **only when `pure_cond` is `true`** (at lines 2528, 2552, 2576, 2589).
   - Never set `flow_elisions` on a predicate with side effects (`!pure_cond`) unless its side effects are preserved (or simply restrict elision to `pure_cond && eval == Some(true)`).
2. In `ExprView::ScalarEq | ScalarLe | ScalarLt | ScalarGt | ScalarGe` (`flow_behavior.rs:3220-3237`): guard `eval_expr_arith` with `if expr_is_pure_arith(self.body, expr)` just like `ExprView::IntBinary` at line 2690.
