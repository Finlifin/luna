# Issue 0253 · Pattern matching on `*(!E T)` (`res.ref match { p! => ..., error _ => ... }` / `let p! = res.ref else { ... }`) omits pointer unwrapping and tag check, unconditionally routing every `error` into the success (`p!`) arm (`O0=11 | O2=11`, expected `42`)

- **Severity**: **Sev-0** (Silent control-flow miscompilation — EVERY `error` value matched through `*(!E T)` skips the `error` arm / `else` branch and unconditionally executes the success (`p!`) arm, plus mistypes `p` as `*(!E T)` and `error e` as `_` / `ANY_TYPE`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `c0a96286`. Originally: `Open` (reproduced on `luna-s1-wave18` / `dev@ba924ba9` with `--sysroot library-s1-wave18`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/patterns.rs:441-545` (`OwnedPatternKind::ErrorOk` and `OwnedPatternKind::ErrorErr` fail to unwrap `TermData::Pointer`)
  - `compiler/fcu_iir/src/llvm_emit.rs:11128-11235` (`PatView::ErrorResult` falls into the `_ =>` "collapsed non-error value" branch for `TermData::Pointer(TermData::ErrorResult { .. })`)

## Authoritative `docs/` Citations

- `docs/control-flow/pattern-matching/index.md` & `docs/algebraic-effect-and-delimited-continuation/error-handling.md`: Pointer auto-deref pattern matching on `*(!E T)` (analogous to `*?T` and `*Enum`) MUST inspect the pointee's error tag, binding `p: *T` on success (`p!`) and `e: *E` on error (`error e`), and MUST NEVER match an `error` value against `p!` (nor skip `error _` on an `error` value).

## Root Cause Analysis

1. **Elaboration (`compiler/fcu_elab/src/patterns.rs:441-545`)**:
   - `OwnedPatternKind::ErrorOk` (lines 446–452) matches `elab.pool().view(scrutinee_ty.core)` directly against `TermData::ErrorResult | DeferredErrorResult` without stripping `TermData::Pointer`. For `*(!MyErr u64)`, it falls into `_ => scrutinee_ty`, mistyping `p` as `*(!MyErr u64)` instead of `*u64`!
   - `OwnedPatternKind::ErrorErr` (lines 469–472) likewise matches `scrutinee_ty.core` directly without stripping `TermData::Pointer`, yielding an empty `err_list` and mistyping `error e` as `TermId::ANY_TYPE` (`_`)!

2. **LLVM Codegen (`compiler/fcu_iir/src/llvm_emit.rs:11128-11235`)**:
   ```rust
   PatView::ErrorResult { label, inner } => {
       let mut eff_scrut_ty = scrut_ty_term;
       while let TermData::Computation { result, .. } = self.fcu.pool.view(eff_scrut_ty) {
           eff_scrut_ty = result;
       }
       match self.fcu.pool.view(eff_scrut_ty) {
           TermData::ErrorResult { errors, result } if !errors.is_empty() => { ... }
           _ => {
               // Collapsed non-error value: Ok pattern matches directly, Err pattern fails!
               if label.is_none() {
                   ... // UNCONDITIONAL SUCCESS!
               } else {
                   *used_fail = true;
                   self.sink.build_br(fail_bb); // UNCONDITIONAL FAILURE!
               }
           }
       }
   }
   ```
   Because `eff_scrut_ty` is `TermData::Pointer(TermData::ErrorResult { .. })`, `llvm_emit.rs:11133` misses `TermData::ErrorResult` and executes the `_ =>` fallback!
   Verified verbatim in `luna dump --emit llvm` on `w78_9b_ptr_error_result_err_branch.fl`:
   ```llvm
   store i8 1, ptr %err_tag_ptr, align 1       ; res = error MyErr.Bad(99)
   store { i8, [1 x i64] } %err_val, ptr %local_0, align 8
   br label %arm_test_1
   arm_test_1:                                 ; ZERO tag check!
     store ptr %local_0, ptr %local_1, align 8
     br label %letpat_ok_4
   letpat_ok_4:
     ret i32 11                                ; ALWAYS takes p! success arm!
   ```
   Even when `error _ => return 42` is written **FIRST** (`w78_9e`), the `_ =>` branch unconditionally jumps to `fail_bb` on `error _` and falls into `p! => return 11`!

## Minimal Self-Contained Repros

### Repro 1 — `res.ref match { p! => 11, error _ => 42 }` on `error` (`O0=11 | O2=11`, expected `42`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w78_wave18/w78_9b_ptr_error_result_err_branch.fl`:

```flurry
enum MyErr {
    Bad(u64),
}

fn main() -> i32 {
    var res: !MyErr u64 = error MyErr.Bad(99u64);
    res.ref match {
        p! => {
            let _ = p;
            return 11;
        },
        error _ => return 42,
    }
}
```

### Repro 2 — `error _ => 42` FIRST on `error` STILL Takes `p! => 11` (`O0=11 | O2=11`, expected `42`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w78_wave18/w78_9e_ptr_error_err_arm_first_on_error.fl`:
```flurry
enum MyErr { Bad(u64) }
fn main() -> i32 {
    var res: !MyErr u64 = error MyErr.Bad(99u64);
    res.ref match {
        error _ => return 42,
        p! => { let _ = p; return 11; },
    }
}
```

### Repro 3 — `let p! = res.ref else { return 42; };` on `error` Skips `else` (`O0=11 | O2=11`, expected `42`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w78_wave18/w78_9c_opt_null_and_err_let_else_ptr_match.fl` (returns `2` because `test_err_let_else_ptr` returned `11` instead of `42`).

## Exact Expected vs Actual Output

| Repro | Expected | Actual `check` | Actual `-O0` | Actual `-O2` |
|---|---|---:|---:|---:|
| `w78_9b_ptr_error_result_err_branch.fl` | `42` | `0` | **`11` (wrong arm!)** | **`11`** |
| `w78_9e_ptr_error_err_arm_first_on_error.fl` | `42` | `0` | **`11` (skipped `error _`!)** | **`11`** |
| `w78_9c` (`test_err_let_else_ptr`) | `42` (code `0`) | `0` | **`2` (skipped `else`!)** | **`2`** |

## Formal Z3 Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w78_wave18/verify_w78_soundness.py`:
- For `tag == 1` (`error`), `buggy_takes_ok = True != sound_takes_ok` and `buggy_takes_err = False` (**SAT** miscompilation counterexample).

## Recommended Fix

1. In `compiler/fcu_elab/src/patterns.rs:441-545`: strip `TermData::Pointer` (remembering `is_ptr = true`) when elaborating `OwnedPatternKind::ErrorOk` and `OwnedPatternKind::ErrorErr`, wrapping the inner payload type back in `TermKey::Pointer(...)` (mirroring `Optional` pointer matching), and mark the matched payload view as layout-dependent on the enclosing `ErrorResult` (`issues/0251`).
2. In `compiler/fcu_iir/src/llvm_emit.rs:11128-11235` (and `10551-10570`): when `eff_scrut_ty` is `TermData::Pointer(inner)` where `inner` is `TermData::ErrorResult { errors, result }`, load the error tag through `scrut_val` (pointer) to test `ok` vs `err`, and project a pointer (`build_struct_gep`) to the payload field (`*T` or `*E`) instead of falling into the `_ =>` collapsed-value fallback.
3. Add end-to-end tests covering `*(!E T)` for both `Ok` and `Err` values, both arm orders, `let p! = res.ref else { ... }`, and `E7303` rejection on overwriting `res` while `p` or `e` is live.
