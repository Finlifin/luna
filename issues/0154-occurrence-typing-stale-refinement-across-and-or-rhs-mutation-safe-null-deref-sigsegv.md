# Issue 0154: Occurrence Typing Keeps Stale Non-Null Refinement Across Mutating `and`/`or` RHS — 100% Safe Null-Pointer Dereference `SIGSEGV` (`O0=139 | O2=0/232`)

- **Severity**: **Sev-0** (100% safe null-pointer dereference `SIGSEGV` + LLVM UB at `-O2` in 8 lines of safe Flurry)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` (reproduced on `sound/fixes@90d3e8f2` / `luna-s1-w7`, `--sysroot library-s1-w7`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:5035, 5070` (`elaborate_if_expr` calls `apply_occurrence_refinement(exec, elab, file, cond_id, true/false)`)
  - `compiler/fcu_elab/src/exprs.rs:26390-26441` (`apply_occurrence_refinement` unconditionally applies refinements from `*l` in `And(*l, *r)` and `Or(*l, *r)` without checking whether `*r` mutates the refined local directly, via pointer alias, via function/closure call, or via effect!)

---

## Authoritative Semantics

- **`docs/types/optional.md` & `docs/types/occurrence-typing.md`**:
  - Occurrence typing may narrow a mutable optional local `x: ?T` to `T` in a branch **only** when `x != null` is guaranteed to hold at entry to that branch.
  - In a short-circuiting condition `L and R` (or `not (L or R)`, or the `else` branch of `L or R`), `R` executes **after** `L` and **before** the branch body. If `R` assigns to `x`, writes through a pointer alias, invokes an impure function/closure, or triggers an effect that may mutate `x`, any refinement established by `L` is **invalidated** before the branch body starts and must NOT be assumed!

---

## Minimal Self-Contained Repros

### Repro A: Direct Assignment in `and` RHS — 8 Lines, Zero Pointers, Zero Calls (`O0=139 SIGSEGV | O2=232`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w34c/o9_occ_and_rhs_direct_assign.fl`:

```flurry
fn main() -> i32 {
    var a: i32 = 42;
    var x: ?*i32 = a.ref;
    if x != null and do { x = null; true } {
        x.*  -- `x` is NULL! Occurrence typing still narrows `x` to `*i32` -> SIGSEGV!
    } else {
        1
    }
}
```

### Repro B: Helper Call Mutating `x.ref` in `and` RHS (`O0=139 SIGSEGV | O2=0`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w34c/o8_occ_and_rhs_mutates_x.fl`:

```flurry
fn set_null(p: *?*i32) -> bool {
    p.* = null;
    true
}

fn main() -> i32 {
    var a: i32 = 42;
    var x: ?*i32 = a.ref;
    if x != null and set_null(x.ref) {
        x.*
    } else {
        1
    }
}
```

### Repro C: Pre-Taken Pointer Alias `p = x.ref` in `and` RHS (`O0=139 SIGSEGV | O2=0`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w34c/o10_occ_and_rhs_alias_pre_taken.fl`:
- `let p = x.ref; if x != null and set_null(p) { x.* }` -> **`check=0 | O0=139 (SIGSEGV) | O2=0`**.

### Repro D: Negated `or` (`not (x == null or set_null_false(x.ref))`) (`O0=139 SIGSEGV | O2=0`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w34c/o11_occ_or_rhs_mutates_x.fl`:
- `if not (x == null or set_null_false(x.ref)) { x.* }` -> **`check=0 | O0=139 (SIGSEGV) | O2=0`**.

### Repro E: `else` Branch of `or` (`if x == null or set_null_false(x.ref) { 1 } else { x.* }`) (`O0=139 SIGSEGV | O2=0`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w34c/o13_occ_else_or_rhs_mutates_x.fl`:
- `if x == null or set_null_false(x.ref) { 1 } else { x.* }` -> **`check=0 | O0=139 (SIGSEGV) | O2=0`**.

---

## Expected vs Actual Output

### Expected
- All five repros MUST reject `x.*` at compile time with **`E2224: cannot dereference value of non-pointer type '?\*i32'`** (matching `o1`–`o6` where mutations inside the branch body already invalidate the refinement).

### Actual (on `luna-s1-w7` / `sound/fixes@90d3e8f2`)
```text
o9_occ_and_rhs_direct_assign.fl:    check=0 | O0=139 (SIGSEGV) | O2=232 (LLVM UB)
o8_occ_and_rhs_mutates_x.fl:        check=0 | O0=139 (SIGSEGV) | O2=0   (LLVM UB)
o10_occ_and_rhs_alias_pre_taken.fl: check=0 | O0=139 (SIGSEGV) | O2=0   (LLVM UB)
o11_occ_or_rhs_mutates_x.fl:        check=0 | O0=139 (SIGSEGV) | O2=0   (LLVM UB)
o13_occ_else_or_rhs_mutates_x.fl:   check=0 | O0=139 (SIGSEGV) | O2=0   (LLVM UB)
```

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w34c/verify_w34c_soundness.py`:
- **SAT (unsound)**: `x_nonnull_after_L = True`, `R_mutates_x_to_null = True` => `x_nonnull_at_branch_entry = False`, yet `elab_narrows_x = True`.
- **UNSAT (soundness restored)**: dropping/invalidating L's refinements whenever `R` may mutate `x` (directly, via pointer write, call, or effect) makes `elab_narrows_x && !x_nonnull_at_branch_entry` unsatisfiable.

---

## Root Cause Analysis

In `compiler/fcu_elab/src/exprs.rs:26404-26415`, `apply_occurrence_refinement` walks `cond_id` *after* `cond_id` has been elaborated and unconditionally applies refinements from both operands of `And` / `Or`:

```rust
OwnedExprKind::Binary(OwnedBinOp::And, l, r) => {
    if truth {
        apply_occurrence_refinement(exec, elab, file, *l, true);
        apply_occurrence_refinement(exec, elab, file, *r, true);
    }
}
OwnedExprKind::Binary(OwnedBinOp::Or, l, r) => {
    if !truth {
        apply_occurrence_refinement(exec, elab, file, *l, false);
        apply_occurrence_refinement(exec, elab, file, *r, false);
    }
}
```

It never checks whether `*r` mutates a local refined by `*l` (via direct assignment `x = null`, pointer write `p.* = null`, impure function/closure/method call `set_null(...)`, or effect request)! Note that `while` loops (`exprs.rs:2036`) already pre-scan the loop body for mutations/pointer writes/calls/effects, whereas `And`/`Or` inside `apply_occurrence_refinement` (used by `if`, `if ... else`, and any negated `not (L or R)`) perform **no** mutation scan on `*r` at all!

Also note the exact same issue can occur inside a single `Eq`/`Ne` expression if one side is a mutating block/call (e.g., `if x != do { x = null; null } { x.* }` or `if do { x = null; null } != x { ... }`), where the right-hand side executes after the left-hand side.

---

## Recommended Fix

1. **Invalidate LHS refinements when RHS may mutate in `apply_occurrence_refinement` (`compiler/fcu_elab/src/exprs.rs:26404-26441`)**:
   - Reuse the existing mutation/call/effect pre-scanner (from `while` loop refinement at `exprs.rs:2036`) on `*r` in both `Binary(And, l, r)` (`truth == true`) and `Binary(Or, l, r)` (`truth == false`):
     - If `*r` directly assigns to a local `loc`, invalidate `loc`'s refinement from `*l` (before applying `*r`'s own refinements).
     - If `*r` contains any pointer write, impure call, closure call, `dyn` call, or effect request, invalidate refinements from `*l` for all mutable (`var`) locals (or all locals whose address was taken / may be aliased — matching `elab.invalidate_mutable_aliases_and_effects()`!).
   - Similarly, in `Eq`/`Ne`, only narrow `x != null` when the other operand is literally `OwnedExprKind::Null` (already checked) AND `var_expr` is a pure local read with no intervening mutation.
   - Check ALL callers of `apply_occurrence_refinement` (including `if`, `while`, `match` guards, ternary/conditional expressions) so none bypass this check.
2. **Regression tests**:
   - Negative `E2224` tests for all five repros (`o8`, `o9`, `o10`, `o11`, `o13`).
   - Positive tests confirming pure `if x != null and y > 0 { x.* }` and `if not (x == null or y == 0) { x.* }` still narrow and run cleanly (`42`).
