# Issue 0136: Unannotated `EffectHandle` with `null` Body Infers Corrupt Optional Type, Bypassing `E7306` (Local `*T` and `0095` `Continuation` Escape) and Crashing LLVM Pre-Opt Verification

- **Severity**: **Sev-0 (Soundness Bypass of `E7306` & `0095` + LLVM-C Verification Crash)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` on `sound/fixes@f43fa7a2` (`luna-s1-w6`, `--sysroot library-s1-w6`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs` (`EffectHandle` result-type inference / unification when `computation` evaluates to bare `null` and a handler arm returns a concrete value `T` such as `*i32`, `builtin.Continuation`, or `Hold`)
  - `compiler/fcu_verify/src/memory_effects.rs:3140–3144` (`verify_return_deps` trusts `type_may_carry_view(ret_ty)` which returns `false` on the unresolved/corrupt optional inner type!)
  - `compiler/fcu_iir/src/llvm_emit.rs` (crashes emitting `insertvalue { i1, i64 } { i1 true, i64 undef }, ptr %..., 1`)

## Authoritative `docs/` Citations
- `docs/type/optional.md` & `docs/algebraic-effect-and-delimited-continuation/index.md`: An `EffectHandle` whose computation produces `null` and whose capturing handler arm produces `T` MUST unify its result type to `?T` (preserving `T`'s exact layout, pointer/view-carrier status, and `E7306` escape checks) regardless of whether the enclosing `let` binding carries an explicit type annotation.
- `docs/resource-management/memory-effects.md`: Returning a local pointer (`*i32`) or dead-frame `builtin.Continuation` MUST always be rejected by `E7306`.

## Summary
When an `EffectHandle` expression is bound to an unannotated `let res = do { ...; null }# { op(k) => <expr_of_type_T> };` (or used directly as a function tail expression without an intermediate typed binding), `fcu_elab` fails to unify the `null` branch's optional element type with the handler arm's type `T`, leaving the `EffectHandle` expression (and `res`) with an unresolved/corrupt optional type (whose inner type lowers to `i64` instead of `ptr` / `{ ptr }`!).

This triggers **two simultaneous failures**:
1. **Complete `E7306` bypass during `luna check` (exit 0)**:
   - Returning a **plain local stack pointer `*i32`** (`local.ref`) via `let res = do { let _ = ping()#; null }# { ping(k) => { let _ = k; local.ref } }; res` passes `luna check` with **0 errors**!
   - Returning an **escaped `builtin.Continuation`** (`so095h_explicit_return_res.fl`, `so095i_single_handler_non_diverging.fl`, `so095c_cont_return_in_struct.fl`) passes `luna check` with **0 errors**, whereas adding the single type annotation `: ?builtin.Continuation` (`so095k_typed_let_res.fl`) immediately triggers `E7306`!
2. **LLVM-C Pre-Opt Verification ICE during `luna build`**:
   - Building any of the above crashes `fcu_iir/src/llvm_emit.rs` with:
     ```text
     LLVM module verification failed (pre-opt): Invalid InsertValueInst operands!
       %opt_val = insertvalue { i1, i64 } { i1 true, i64 undef }, ptr %cap_slot, 1
     ```
     (or `{ ptr } %agg_ins` for `?Hold`), confirming that `OptionalPresent` was given `{ i1, i64 }` (default/unresolved inner type!) while the arm value has LLVM type `ptr` / `{ ptr }`.

## Minimal Self-Contained Repros

### Repro 1: Plain Local `*i32` Escapes `E7306` + LLVM ICE (`so095_unannotated_handle_ptr_escape.fl`)
```flurry
effect ping(catch k: builtin.Continuation) -> i32;

fn dangling_opt() -> ?*i32 {
    var local: i32 = 42;
    let res = do {
        let _ = ping()#;
        null
    }# {
        ping(k) => {
            let _ = k;
            local.ref
        },
    };
    res
}

fn main() -> i32 {
    dangling_opt() match {
        p? => p.*,
        null => 0,
    }
}
```

### Repro 2: Escaped `builtin.Continuation` Bypasses `0095` `E7306` (`so095h_explicit_return_res.fl`)
```flurry
effect get_local() -> i32;
effect pause(catch k: builtin.Continuation) -> i32;

fn worker() -> #[pause, get_local] i32 {
    let x = pause()#;
    x + get_local()#
}

fn steal_ret_res() -> ?builtin.Continuation {
    var local: i32 = 42;
    let res = do {
        do {
            let _ = worker();
            null
        }# {
            pause(k) => k,
        }
    }# {
        get_local() => local,
    };
    return res;
}

fn main() -> i32 {
    let _ = steal_ret_res();
    0
}
```
*(Contrast: changing ONLY line 10 to `let res: ?builtin.Continuation = do { ... };` in `so095k_typed_let_res.fl` immediately produces `[E7306] cannot return pointer or view referencing a temporary value`!)*

### Repro 3: Single-Handler Local Pointer Inside Captured `Continuation` (`so095i_single_handler_non_diverging.fl`)
```flurry
effect pause(catch k: builtin.Continuation) -> i32;

fn steal_local() -> ?builtin.Continuation {
    var x: i32 = 42;
    let px = x.ref;
    let res = do {
        let a = pause()#;
        let _ = a + px.*;
        null
    }# {
        pause(k) => k,
    };
    res
}

fn main() -> i32 {
    let _ = steal_local();
    0
}
```

## Exact Expected vs Actual Output
Commands run against `tmp/formals/deep-audit/luna-current` (`luna-s1-w6`, `sound/fixes@f43fa7a2`) with `--sysroot tmp/formals/deep-audit/library-s1-w6 --cache-dir tmp/formals/deep-audit/cache-s1-w6`:

| Repro | Expected | Actual `check` | Actual `build` (`-O0` / `-O2`) |
|---|---|---|---|
| `so095_unannotated_handle_ptr_escape.fl` | `E7306` on `res` | **exit 0** | **LLVM ICE**: `insertvalue { i1, i64 } ..., ptr %cap_slot, 1` |
| `so095h_explicit_return_res.fl` | `E7306` on `return res` | **exit 0** | **LLVM ICE**: `insertvalue { i1, i64 } ..., ptr %load_1, 1` |
| `so095i_single_handler_non_diverging.fl` | `E7306` on `res` | **exit 0** | **LLVM ICE** |
| `so095c_cont_return_in_struct.fl` | `E7306` on `Hold { k }` | **exit 0** | **LLVM ICE**: `insertvalue { i1, i64 } ..., { ptr } %agg_ins, 1` |
| `so095k_typed_let_res.fl` (control with `: ?builtin.Continuation`) | `E7306` | **exit 1 (`E7306`)** | — |

## Formal Verification (Z3)
Modeled in `tmp/formals/deep-audit/round-84a05d05/w29/verify_w29_soundness.py`:
- `0136 Unannotated null-body handle infers non-carrier -> bypasses E7306`: **SAT**.

## Root Cause & Recommended Fix
1. **`compiler/fcu_elab/src/exprs.rs`**: When elaborating `ExprView::EffectHandle` without an outer expected type, unify the computation result type with every `Capturing` handler arm result type (including bidirectional optional lifting: `null` + `T` -> `?T` with resolved `T`, NEVER leaving `Optional(Meta/Any)` uninstantiated in `body.tys` or `OptionalPresent`!).
2. **`compiler/fcu_verify/src/memory_effects.rs`**: In `type_may_carry_view`, treat `TermId::ANY_TYPE` / unresolved `Meta` / `Optional(ANY_TYPE)` conservatively as `true` (may carry a view!) so an unresolved/error type can NEVER silently bypass `E7306` return-escape verification.
