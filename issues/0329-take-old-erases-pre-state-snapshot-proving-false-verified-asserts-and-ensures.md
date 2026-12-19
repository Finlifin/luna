# Issue 0329: `'old` (`OwnedExprKind::TakeOld`) Completely Erases Pre-State Snapshot and Scope Check — Falsely Proves Mutated `x == x'old` and Elides `asserts` in `verified fn`

- **Severity**: Sev-0 (Complete verification soundness collapse — `verified fn` statically proves false post-mutation invariants `x == x'old` / `x'old == 999` and elides runtime `asserts`; `'old` also silently accepted in arbitrary runtime code)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: Open on `dev@c0029b89` (`luna-s1-perf2`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:3580` (`OwnedExprKind::TakeOld(inner) => elaborate_expr(exec, elab, file, *inner, expected)`)
  - `compiler/fcu_verify/src/flow_behavior.rs` (receives plain current-state local read instead of an entry-state snapshot expression, so `arith_prover` proves `x == x` tautologically after `x` is mutated!)

## Authoritative Specification

- `docs/others/view-taking.md:46-48`:
  > ### `'old`
  > 用于在 `ensures` 后置条件中引用函数入口处参数状态的快照（如 `param'old`），按函数契约的入口快照边界采集，不可用于普通函数体表达式。
- `docs/resource-management/memory-views.md:94` & `docs/resource-management/contracts-and-verification.md`:
  - `expr'old` denotes the pre-state (function-entry) snapshot of `expr`, valid exclusively inside `ensures` postconditions (never as an identity alias for the current mutated value inside a function body).

## Minimal Self-Contained Repros

### Repro A — `verified fn` mutates `x` from `0` to `999`, yet statically proves `asserts(x == x'old)` AND `asserts(x'old == 999)` (`w96_14c_take_old_proves_current_val_as_old.fl`)

```flurry
verified fn test_old_bug() -> i32 {
    var x: i32 = 0;
    x = 999;
    -- `x'old` MUST refer to entry value (or be rejected outside `ensures`), NEVER current `x == 999`!
    asserts(x == x'old);
    asserts(x'old == 999);
    return x;
}

fn main() -> i32 {
    return test_old_bug();
}
```

### Repro B — `'old` silently accepted in ordinary runtime function body and evaluates to post-mutation value `42` (`w97_17b_take_old_outside_spec_safe.fl`)

```flurry
pub fn main() -> i32 {
    var x: i32 = 10;
    x = 42;
    x'old
}
```

## Expected vs Actual Output

- **Expected**:
  - Both Repro A and Repro B MUST be rejected at `luna check` because `'old` is only legal inside `ensures` postconditions (`docs/others/view-taking.md:48`), AND inside `ensures`, `x'old` MUST denote the function-entry value (`0` / `10`), never the mutated post-state (`999` / `42`).
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` -> `luna-s1-perf2`, `--sysroot library`):
  - `w96_14c_take_old_proves_current_val_as_old.fl`:
    - `luna check`: **`exit 0`** (0 diagnostics — `verified fn` accepts BOTH `asserts(x == x'old)` and `asserts(x'old == 999)`!)
    - `--opt-level 0`: **`exit 231`** (`999 & 0xFF = 231` — BOTH `asserts` pass/elide!)
    - `--opt-level 2`: **`exit 231`**
  - `w97_17b_take_old_outside_spec_safe.fl`:
    - `luna check`: **`exit 0`**
    - `--opt-level 0`: **`exit 42`**, `--opt-level 2`: **`exit 42`** (`x'old` returns the mutated value `42` instead of rejecting or returning `10`!)

## Root Cause Analysis

At `compiler/fcu_elab/src/exprs.rs:3580`, `OwnedExprKind::TakeOld` is implemented as a one-line identity pass-through:

```rust
OwnedExprKind::TakeOld(inner) => elaborate_expr(exec, elab, file, *inner, expected),
```

1. No modal flag (e.g. `UnitModalFlags::IN_ENSURES`) is checked, so `'old` is accepted anywhere in safe, unsafe, or verified function bodies.
2. No `BodyIr` entry-snapshot node or pre-state capture binding is emitted — `'old` is completely discarded during elaboration, turning `x'old` into a plain read of the current post-mutation variable `x`.
3. Consequently, `fcu_verify` (`flow_behavior.rs` / `arith_prover.rs`) sees `asserts(x == x)` after `x = 999`, statically proves the tautology `999 == 999`, and marks the verification contract satisfied.

## Formal Z3 Verification

Proven in `tmp/formals/deep-audit/round-84a05d05/w97_wave37/verify_w97_soundness.py` (`T2a`/`T2b`/`T2c`):
- `T2a` (`SAT`): with `x_entry = 0, x_post = 999`, the identity lowering `eval_old = x_post` satisfies `x_post == eval_old` while violating `x_post == x_entry`.
- `T2b` (`SAT`): `'old` is accepted when `in_ensures = False`.
- `T2c` (`UNSAT`): binding `eval_old = x_entry` makes `x_post == eval_old` unsatisfiable after mutation `x_entry = 0, x_post = 999`.

## Recommended Fix

1. Track `UnitModalFlags::IN_ENSURES` while elaborating `where ensures ...` clauses, and emit a hard elaboration error when `OwnedExprKind::TakeOld` appears outside `IN_ENSURES`.
2. Introduce a dedicated `BodyIr` / `Iir` pre-state snapshot expression (or entry-snapshot synthetic locals captured before body execution for parameters / dereferenced parameter targets referenced inside `'old`) so `fcu_verify`, `arith_prover`, and runtime contract lowering all evaluate `expr'old` against the true function-entry state.
