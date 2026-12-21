# Issue 0279: `elaborate_closure_expr` Ignores Explicit Return Type Annotation When Body Ends in `return`, Typing Closure as `-> never` and Emitting `void` + `unreachable` UB (`SIGSEGV`)

- **Severity**: Sev-0 (Every closure whose body ends in `return expr;` — even with an explicit `-> T` return annotation — is typed as `fn(...) -> never`, lowered as `void`, drops its return value, unifies with arbitrary caller types, and emits LLVM `unreachable` at the call site -> `SIGSEGV` at `-O0`, UB at `-O2`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `52709122`. Originally: Open on `luna-s1-astra2` (`dev@f5b1ca64`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:19830-19854` (`elaborate_closure_expr`: `sig_result` uses `body_ty.core` instead of `ret_exp` whenever `ret_exp` is not `TermData::Computation`, turning any `return`-terminated closure body into `TermId::NEVER`)

## Authoritative Specification
- `docs/functions/closures.md` & `docs/types/never.md`:
  - A closure `|x: T| -> R { return e; }` with explicit return type `R` (or inferred return type from `return` statements) has signature `fn(T) -> R`, NOT `fn(T) -> never`. Returning `e: R` returns `R` to the caller of the closure.

## Minimal Self-Contained Repro (`w85_3_closure_return_stmt_becomes_never_ub.fl`)
```flurry
^attrs.compilation.inline_never
fn call_returning_closure(x: i32) -> i32 {
    let f = |n: i32| -> i32 {
        return n + 1i32;
    };
    return f(x);
}

fn main() -> i32 {
    return call_returning_closure(41i32);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Expected**: `check_rc=0`, `O0=42 | O2=42`.
- **Actual**: `check_rc=0`, **`O0=139 (SIGSEGV) | O2=232 (LLVM unreachable UB)`**!
- Emitted LLVM IR (`luna dump --emit llvm`):
  ```llvm
  define fastcc i32 @call_returning_closure(i32 %0) {
    ...
    call fastcc void %cl_fn(ptr %local_1, i32 %load_0)
    unreachable
  }
  define fastcc void @closure0(ptr %0, i32 %1) {
    ...
    ret void
  }
  ```

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w85_wave25/verify_w85_soundness.py::verify_0279_closure_return_stmt_never`:
- Counterexample: `[has_ret_exp = True, ret_exp_is_comp = False, body_ty_is_never = True, uses_ret_exp_for_non_comp = False]` (SAT).
- Fix soundness: `uses_ret_exp_for_non_comp == True` proves `emits_unreachable_ub` UNSAT.

## Root Cause Analysis
In `compiler/fcu_elab/src/exprs.rs:19830-19854`:
```rust
let sig_result = match ret_exp {
    Some(exp) if matches!(elab.pool().view(exp.core), TermData::Computation { .. }) => exp.core,
    _ => {
        ...
        if !body_effs.is_empty() {
            ... result: body_ty.core ...
        } else {
            body_ty.core
        }
    }
};
```
When a closure body ends in `return expr;`, `elaborate_expr` returns `body_ty = TermId::NEVER` (because `return` diverges in block position). Because `ret_exp = Some(i32)` is NOT `TermData::Computation`, `sig_result` falls into `_ => body_ty.core` and silently overwrites the explicit `-> i32` annotation with `TermId::NEVER`! (Similarly, an unannotated closure `|n: i32| { return n + 1i32; }` never collects return-statement types, also inferring `never`.) Codegen then lowers the closure function as `void` (discarding the returned `i32`!) and emits `unreachable` immediately after calling `%cl_fn`, causing `SIGSEGV` / UB and also allowing `f()` to unify with any caller type (`*u64`, `Linear`, etc.)!

## Recommended Fix
1. In `elaborate_closure_expr` (`exprs.rs:19830-19854`), compute `base_result`: when `ret_exp` is `Some(exp)` (and non-`Any`), use `exp.core` (preserving any inferred `body_effs` wrapper when `exp.core` is not already `TermData::Computation`), rather than `body_ty.core`!
2. When `ret_exp` is `None` and `body_ty.core == TermId::NEVER`, collect the unified types of `ExprView::Return(e)` statements inside the closure body (matching function return-type inference) instead of typing the closure as `-> never`.
