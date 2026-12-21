# Issue 0295: Unannotated Closure Leaves `expected_return_ty = None`, Bypassing All `return`/`?`/`!` Type Checks — 100%-Safe Pointer Type Confusion `SIGSEGV` (`O0=139`, `O2=0`) & LLVM Verifier Crash

- **Severity**: **Sev-0** (6-line 100%-safe arbitrary pointer `transmute<*T, *U>` causing `SIGSEGV` at `-O0` and `-O0`/`-O2` UB divergence `139` vs `0`; plus `luna check` false-accept followed by LLVM verifier ICE on `?` and `!` propagation inside unannotated closures)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `52709122`. Originally: `Open` (reproduced on `luna-s1-astra2` / `dev@f5b1ca64`, `--sysroot library-s1-astra2`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:19831-19937` (`elaborate_closure_expr` sets `elab.expected_return_ty = ret_exp` where `ret_exp` is `None` for unannotated closures, then adopts `body_ty.core` as the closure's return type without unifying with any `return`/`?`/`!` exit inside the body!)
  - `compiler/fcu_elab/src/exprs.rs:2295-2327` (`OwnedExprKind::Return` only checks `unify_expected` inside `if let Some(exp) = ret_exp`)
  - `compiler/fcu_elab/src/exprs.rs:2941-2961, 3080-3104` (`ErrorPropagate` `!` and `OptionPropagate` `?` skip `E2241` when `elab.expected_return_ty` is `None` and emit `Return` with `v_ty` instead of the closure's inferred return type)

---

## Authoritative Specification

- **`docs/functions/closures.md` & `docs/type/inference.md`**:
  - Every `return expr;`, `?` (`OptionPropagate`), and `!` (`ErrorPropagate`) inside a closure MUST unify with the closure's return type (and with its tail expression when the return type is inferred).
  - Returning a value of type `*u64` from a closure whose inferred return type is `**i32` MUST be rejected with a type mismatch error (`E2204`), and using `?` / `!` in a closure whose inferred return type is non-optional / non-fallible (`i32`) MUST be rejected with `E2241` (or infer `?i32` / `!BoomErr i32` consistently across all return paths).

---

## Minimal Self-Contained Repros

### Repro A — 100%-Safe Arbitrary Pointer Type Confusion `SIGSEGV` (`w88_5e_closure_early_ret_sigsegv.fl`)

```flurry
fn main() -> i32 {
    var zero: u64 = 0u64;
    var good: i32 = 42;
    var good_ptr: *i32 = good.ref;
    -- Unannotated closure: early `return` returns `*u64` (pointing at 0u64),
    -- while tail expression has type `**i32`!
    -- Both `*u64` and `**i32` lower to LLVM opaque `ptr`, so LLVM verifier passes!
    let f = |flag: bool, p_bad: *u64, p_good: **i32| {
        if flag {
            return p_bad;
        }
        p_good
    };
    let forged: **i32 = f(true, zero.ref, good_ptr.ref);
    -- Dereferences 0u64 as `*i32` -> 100%-safe NULL dereference SIGSEGV!
    forged.*.*
}
```

### Repro B — Unannotated Closure with `?` Passes `luna check`, Crashes LLVM Verifier (`w88_5_opt_prop_closure.fl`)

```flurry
fn main() -> i32 {
    let f = |x: ?i32| {
        let v = x?;
        v + 1
    };
    let a = f(null);
    a
}
```

### Repro C — Unannotated Closure with `!` Passes `luna check`, Crashes LLVM Verifier (`w88_5b_err_prop_closure.fl`)

```flurry
enum BoomErr {
    Fail(i32),
}

fn main() -> i32 {
    let f = |x: !BoomErr i32| {
        let v = x!;
        v + 1
    };
    f(error BoomErr.Fail(7))
}
```

---

## Exact Expected vs Actual Output

Commands executed against `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2`:

1. **`w88_5e_closure_early_ret_sigsegv.fl`**:
   - **Expected**: `luna check` MUST reject `return p_bad;` with type mismatch (`*u64` vs `**i32`).
   - **Actual**:
     - `luna check`: **`CHECK_RC=0`** (ZERO diagnostics!)
     - `luna build --opt-level 0` & `--opt-level 2`: **`BUILD_RC: O0=0 O2=0`**
     - Native execution: **`RUN_O0=139` (`Segmentation fault`)**, **`RUN_O2=0`** (`-O0` vs `-O2` UB divergence!)
2. **`w88_5_opt_prop_closure.fl`**:
   - `luna check`: **`CHECK_RC=0`**
   - `luna build` (`-O0` and `-O2`): **`BUILD_RC=1`** — LLVM verifier crash:
     ```
     LLVM module verification failed (pre-opt): Function return type does not match operand type of return inst!
       ret { i1, i32 } zeroinitializer
      i32
     ```
3. **`w88_5b_err_prop_closure.fl`**:
   - `luna check`: **`CHECK_RC=0`**
   - `luna build` (`-O0` and `-O2`): **`BUILD_RC=1`** — LLVM verifier crash:
     ```
     LLVM module verification failed (pre-opt): Function return type does not match operand type of return inst!
       ret { i8, [1 x i32] } %err_val
      i32
     ```

---

## Root Cause Analysis

1. In `compiler/fcu_elab/src/exprs.rs:19831-19875` (`elaborate_closure_expr`), when a closure has no explicit `-> R` annotation and no contextual `expected_sig`, `ret_exp` is `None`.
2. Line 19869 replaces `elab.expected_return_ty` with `None` while elaborating the closure body.
3. Because `elab.expected_return_ty` is `None`:
   - `OwnedExprKind::Return` (`exprs.rs:2295-2327`) skips `unify_expected` completely — ANY arbitrary type (`*u64`, `StructA`, `i64`, etc.) is emitted unchecked in `ExprView::Return`!
   - `OptionPropagate` `?` (`exprs.rs:3076-3104`) and `ErrorPropagate` `!` (`exprs.rs:2937-2961`) skip `E2241` and synthesize `Return(null: ?T)` / `Return(Failure(e): !E T)` while returning unwrapped `T` to the enclosing block!
4. After elaborating the body, `elaborate_closure_expr` (`exprs.rs:19913-19937`) sets the closure's signature return type to `body_ty.core` (the tail expression type `**i32` / `i32`), completely ignoring the types of all `Return` instructions inside the body!
5. When the mismatched early `return` type happens to share an LLVM physical representation with the tail type (such as ANY two pointer types `*u64` and `**i32`, which both lower to LLVM opaque `ptr`, or any two same-layout structs/enums), LLVM's module verifier passes silently and emits a **100%-safe arbitrary `transmute`** (`SIGSEGV` at `-O0`, UB miscompilation at `-O2`)!
6. (Note: This is distinct from Issue `0279`, which concerns *annotated* closures `|x| -> R { return e; }` ignoring `ret_exp` when `body_ty == Never`, and distinct from Issue `0287`, which concerns top-level `const`/`static` initializers lacking any return boundary.)

### Suggested Fix
- Track inferred return types in `UnitElab` across all `Return`, `OptionPropagate`, and `ErrorPropagate` sites within an unannotated closure body (and unify them with `body_ty` when `body_ty != Never`, rejecting mismatches with `E2204` / `E2241` and propagating wrapper coercions such as `T -> ?T` / `T -> !E T` onto the tail expression if `?`/`!` infers an optional/error return type, or requiring an explicit return annotation for `?`/`!`).
- Formal Z3 proof (`tmp/formals/deep-audit/round-84a05d05/w88_wave28/verify_w88_soundness.py`): `[0295] Bug SAT` + `[0295] Fix UNSAT`.
