# Issue 0351 · Contract predicates (`asserts`, `assumes`, `invariant`, `requires`, `ensures`) discard condition types without unifying against `bool`, silently accepting non-`bool` contracts and crashing LLVM verifier

- **Severity**: Sev-1 (Type-checker false accept on contract predicates + LLVM pre-opt verifier ICE on `asserts`/`assumes` + silent non-bool `requires`/`ensures`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `e8c9a978`. Originally: Open (reproduced on `luna-s1-astra4` / `dev@f9e2bf73`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:3478-3534` (`OwnedExprKind::Assumes`, `Asserts`, `Invariant`)
  - `compiler/fcu_elab/src/executor.rs:3425-3432, 3495-3505` (`OwnedClauseConstraintKind::Requires`, `Ensures`)
- **Authoritative Spec**:
  - `docs/resource-management/contracts-and-verification.md`: `asserts`, `assumes`, `invariant`, `requires`, and `ensures` are boolean predicates and must reject non-`bool` expressions at compile time (`E2202`).

---

## Root Cause Analysis

1. **Inline predicates (`compiler/fcu_elab/src/exprs.rs:3478-3534`)**:
   ```rust
   OwnedExprKind::Assumes(cond) => {
       let (c_e, _) = elaborate_expr(exec, elab, file, *cond, Some(TypeRef::from_closed(TermId::BOOL)))?;
       ...
   }
   OwnedExprKind::Asserts(cond) => {
       let (c_e, _) = elaborate_expr(exec, elab, file, *cond, Some(TypeRef::from_closed(TermId::BOOL)))?;
       ...
   }
   OwnedExprKind::Invariant(cond) => {
       let (c_e, _) = elaborate_expr(exec, elab, file, *cond, Some(TypeRef::from_closed(TermId::BOOL)))?;
       ...
   }
   ```
   All three pass `Some(BOOL)` as a hint but discard the elaborated condition type `_` without calling `unify_expected(elab, cond_ty, BOOL, span)`. Consequently, `asserts(0xDEAD_BEEFu64)` and `assumes(0xDEAD_BEEFu64)` pass `luna check` (`CHECK=0`) and crash LLVM's pre-opt verifier with `Branch condition is not 'i1' type! br i64 3735928559`.

2. **Signature `requires` / `ensures` clauses (`compiler/fcu_elab/src/executor.rs:3425-3432, 3495-3505`)**:
   ```rust
   OwnedClauseConstraintKind::Requires(e) => {
       if let Ok((ir, _)) = elaborate_expr(self, elab, file, *e, None) {
           pre_exprs.push(ir);
       }
   }
   ```
   Passes `None` as expected type and discards `_` without unifying with `BOOL`, AND silently swallows `Err(_)`! Thus `where requires x, ensures x` (with `x: u64`) compiles and executes with zero errors (`CHECK=0 | O0=42 | O2=42`)!

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: `asserts(0xDEAD_BEEFu64)` & `assumes(0xDEAD_BEEFu64)` Crash LLVM Verifier (`w102_4f_asserts_nonbool.fl` & `w102_4g_assumes_nonbool.fl`)
```flurry
fn main() -> i32 {
    asserts(0xDEAD_BEEFu64);   // also reproduces with: assumes(0xDEAD_BEEFu64);
    0
}
```
- **Expected**: Compile-time `E2202` (`expected bool, found u64`).
- **Actual (`luna-s1-astra4`)**: `CHECK=0`, `luna build` (`-O0` & `-O2`) crashes LLVM pre-opt verifier:
  ```text
  LLVM module verification failed (pre-opt): Branch condition is not 'i1' type!
    br i64 3735928559, label %chk_ok_0, label %chk_trap_1
  ```

### Repro 2: `where requires x, ensures x` Accepts `u64` Silently (`w102_4h_requires_ensures_nonbool.fl`)
```flurry
fn bad_req(x: u64) -> i32
where
    requires x,
    ensures x,
{
    42
}

fn main() -> i32 {
    bad_req(0xDEAD_BEEFu64)
}
```
- **Expected**: Compile-time `E2202` (`expected bool, found u64`) on both `requires x` and `ensures x`.
- **Actual (`luna-s1-astra4`)**: `CHECK=0 | B0=0 B2=0 | O0_RC=42 | O2_RC=42`!

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w102_wave42/verify_w102_soundness.py`:
- `0351`: **SAT** witness (`cond_ty=2 (u64), unified_bool=False`); **UNSAT** when every contract predicate unifies against `bool`.

---

## Recommended Fix

1. In `compiler/fcu_elab/src/exprs.rs:3478-3534` (`Assumes`, `Asserts`, `Invariant`), unify `unwrap_computation(elab.pool(), cond_ty)` against `TypeRef::from_closed(TermId::BOOL)` via `unify_expected`.
2. In `compiler/fcu_elab/src/executor.rs:3425-3505` (`elaborate_fn_contracts`), pass `Some(TypeRef::from_closed(TermId::BOOL))` for `Requires` and `Ensures`, unify the resulting type against `BOOL` (ignoring non-value trait/type constraints only if already handled separately by `sigs.rs`), and propagate elaboration errors rather than silently dropping `Err(_)`.
