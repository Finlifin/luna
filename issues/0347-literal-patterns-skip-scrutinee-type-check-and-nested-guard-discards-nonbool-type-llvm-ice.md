# Issue 0347 · Literal patterns (`OwnedPatternKind::Const`) skip scrutinee type checks in `let ... else` and nested `OwnedPatternKind::Guard` discards non-`bool` guard types, causing wrong matches and LLVM verifier ICEs

- **Severity**: Sev-1 (Type soundness violation in pattern matching: `bool` literal matches `i32`, integer literal compares against raw `*i32` pointer in safe code, and `str` literal / non-`bool` nested guard pass `luna check` and crash LLVM's pre-opt verifier)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `e8c9a978`. Originally: Open (reproduced on `luna-s1-astra4` / `dev@f9e2bf73`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/patterns.rs:746-974` (`OwnedPatternKind::Const` literal arms: `Bool`, `Char`, `Integer`, `Float`, `String`)
  - `compiler/fcu_elab/src/patterns.rs:3103-3116` (`OwnedPatternKind::Guard`)
- **Authoritative Spec**:
  - `docs/control-flow/pattern-matching/index.md` §基本模式 (L70, L81): literal patterns must match the scrutinee's type, and pattern guards (`pat if cond`) require a `bool` condition (`E2202`).
  - Note: Distinct from Issue `0258` (which covers exhaustiveness/irrefutability of `Then` and nested `Guard`). Here, `OwnedPatternKind::Guard` fails to unify `g_ty` with `bool` even when the match IS exhaustive, and `OwnedPatternKind::Const` never unifies literal pattern types with `scrutinee_ty`.

---

## Root Cause Analysis

1. **Literal patterns never verify `scrutinee_ty` (`compiler/fcu_elab/src/patterns.rs:746-974`)**:
   ```rust
   OwnedExprKind::Lit(OwnedLit::Bool(b)) => Ok(ElabPattern::exact(
       elab.body.pat_lit_inline(PatInlineLit::Bool(*b), span),
       PaPattern::Bool(*b),
   )),
   OwnedExprKind::Lit(OwnedLit::Char(c)) => Ok(...),
   OwnedExprKind::Lit(OwnedLit::Integer(s)) => { ... }
   OwnedExprKind::Lit(OwnedLit::String(s)) => { ... }
   ```
   None of these literal arms checks whether `scrutinee_ty` is compatible with the literal's type (`bool`, `char`, integer/BitVec, float, `str`). While `match` happens to catch some mismatches later via `pattern_automata` (`E2304`), `let ... else` does not run `pattern_automata` type-checking:
   - `let true = 1i32 else { return 0; };` compiles cleanly and **matches** `1i32`!
   - `let 0 = p else { return 1; };` (where `p: *i32`) compiles cleanly and compares a raw pointer against integer `0` in 100%-safe code!
   - `let "hello" = 1i32 else { return 0; };` passes `luna check` and crashes LLVM's pre-opt verifier (`Both operands to ICmp instruction are not of the same type! %pat_teq = icmp eq i32 %load_0, ptr @cstr_2`)!

2. **Nested `OwnedPatternKind::Guard` discards the guard expression's type (`compiler/fcu_elab/src/patterns.rs:3103-3116`)**:
   ```rust
   OwnedPatternKind::Guard(inner_id, guard_expr) => {
       let inner = elaborate_pattern(exec, elab, file, *inner_id, scrutinee_ty, mutable)?;
       let (g_expr, _) = elaborate_expr(
           exec,
           elab,
           file,
           *guard_expr,
           Some(TypeRef::from_closed(TermId::BOOL)),
       )?;
       Ok(ElabPattern::approx(
           elab.body.pat_guard(inner.pat_id, g_expr, span),
           inner.pa_pat,
       ))
   }
   ```
   `g_ty` is discarded as `_` and never unified against `TermId::BOOL`. Thus a nested guard such as `((a if 0xDEAD_BEEFu64), b) => ...` (even in an exhaustive `match` with `_ => 0`) passes `luna check` (`CHECK=0`) and crashes LLVM's pre-opt verifier (`Branch condition is not 'i1' type! br i64 3735928559`).

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: `bool` Literal Matches `i32` in `let ... else` (`w101_6a_let_lit_type_mismatch.fl`)
```flurry
fn main() -> i32 {
    let x: i32 = 1;
    let true = x else { return 0; };
    42
}
```
- **Expected**: Compile-time `E2202` type mismatch (`expected i32, found bool`).
- **Actual (`luna-s1-astra4`)**: `CHECK=0 | B0=0 B2=0 | O0_RC=42 | O2_RC=42`.

### Repro 2: Integer Literal Matches Against `*i32` Pointer in Safe Code (`w101_6c_let_int_on_ptr.fl`)
```flurry
fn main() -> i32 {
    let x: i32 = 42;
    let p: *i32 = x.ref;
    let 0 = p else { return 1; };
    0
}
```
- **Expected**: Compile-time `E2202` type mismatch (`expected *i32, found integer`).
- **Actual (`luna-s1-astra4`)**: `CHECK=0 | B0=0 B2=0 | O0_RC=1 | O2_RC=1`.

### Repro 3: String Literal on `i32` Passes `luna check`, Crashes LLVM Verifier (`w101_6b_let_str_lit_on_int.fl`)
```flurry
fn main() -> i32 {
    let x: i32 = 1;
    let "hello" = x else { return 0; };
    42
}
```
- **Expected**: Compile-time `E2202` type mismatch (`expected i32, found str`).
- **Actual (`luna-s1-astra4`)**: `CHECK=0`, `luna build` (`-O0` & `-O2`) crashes LLVM verifier:
  ```text
  LLVM module verification failed (pre-opt): Both operands to ICmp instruction are not of the same type!
    %pat_teq = icmp eq i32 %load_0, ptr @cstr_2
  ```

### Repro 4: Non-`bool` Nested Pattern Guard Passes `luna check`, Crashes LLVM Verifier (`w101_5g_nested_guard_nonbool_tuple.fl`)
```flurry
fn f(p: Tuple<i32, i32>) -> i32 {
    p match {
        ((a if 0xDEAD_BEEFu64), b) => a + b,
        _ => 0,
    }
}

fn main() -> i32 {
    f((1, 2))
}
```
- **Expected**: Compile-time `E2202` type mismatch (`expected bool, found u64`).
- **Actual (`luna-s1-astra4`)**: `CHECK=0`, `luna build` (`-O0` & `-O2`) crashes LLVM verifier:
  ```text
  LLVM module verification failed (pre-opt): Branch condition is not 'i1' type!
    br i64 3735928559, label %pat_gok_3, label %arm_test_2
  ```

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w101_wave41/verify_w101_soundness.py`:
- `0347-A`: **SAT** witness (`lit_ty=1 (bool), scrut_ty=2 (i32), lit_type_checked=False`); **UNSAT** when literal patterns unify against `scrutinee_ty`.
- `0347-B`: **SAT** witness (`guard_ty=2 (u64), guard_unified_bool=False => llvm_br_non_i1=True`); **UNSAT** when nested `Guard` unifies `g_ty` with `bool`.

---

## Recommended Fix

1. In `compiler/fcu_elab/src/patterns.rs:746-974` (`OwnedPatternKind::Const`): unify every literal pattern (`Bool`, `Char`, `Integer`, `Float`, `String`) against `scrutinee_ty` (respecting concrete integer/BitVec/float/str/pointer-auto-deref compatibility) and emit `E2202` on mismatch.
2. In `compiler/fcu_elab/src/patterns.rs:3103-3116` (`OwnedPatternKind::Guard`): unify `unwrap_computation(elab.pool(), g_ty)` against `TypeRef::from_closed(TermId::BOOL)` via `unify_expected` (matching top-level match arm guards).
