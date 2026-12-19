# Issue 0187: Comparing `?T == T` or `?T != T` Passes `luna check` Without Wrapping RHS in `OptionalPresent`, Crashing LLVM Verification

- **Severity**: Sev-1 (Compiler ICE / LLVM Module Verification Failure on typechecked safe Flurry code)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `839e4c46`. Originally: Open (verified on `sound/fixes@caae69a5`, `luna-s1-wave17`)
- **Affected Subsystems**:
  - `compiler/fcu_elab/src/exprs.rs:23070-23076, 23414-23438, 23712` (`elaborate_binary_expr` & `check_binary_op_types`)
  - `compiler/fcu_iir/src/llvm_emit.rs:7750-7770, 9726-9777` (`emit_term_eq` for `TermData::Optional`)

## Authoritative Specification Citations
- `docs/type/qualified-types/optional-type.md:21-25, 97`:
  > `?T` 的存在分支保存完整 `T`，缺失分支为该层 `null`。已具有具体类型的值注入外层 optional 时保留整个源值，不递归改写内部缺失状态。
  > 检查顺序为目标类型、源具体类型、是否已有相同类型、所需外层注入、表示计划。

## Minimal Self-Contained Repros

### Repro 1: Literal RHS (`w53_1b_opt_eq_crash.fl`)
```flurry
fn main() -> i32 {
    let oi: ?i32 = 42;
    let of: ?f64 = 3.5;
    if oi == 42 and of == 3.5 {
        return 42;
    }
    return 1;
}
```

### Repro 2: Variable RHS and `!=` (`w53_2e_opt_eq_var_crash.fl`)
```flurry
fn test_var_rhs() -> i32 {
    let oi: ?i32 = 42;
    let x: i32 = 42;
    if oi == x { 1 } else { 0 }
}

fn test_ne_lit() -> i32 {
    let oi: ?i32 = 42;
    if oi != 42 { 0 } else { 1 }
}

fn main() -> i32 {
    test_var_rhs() + test_ne_lit()
}
```

## Expected vs Actual Output
- **Expected**: Either `fcu_elab` inserts the required optional injection (`OptionalPresent(rhs)`) when unifying `r_ty = T` against `l_ty = ?T` (so `oi == 42`, `of == 3.5`, `oi == x`, `oi != 42` compile cleanly and evaluate to `true`/`false`), OR if implicit optional lifting on `==` is disallowed, `luna check` emits a clean `E2202` type error (consistent with `42 == oi`, which already emits `E2202: expected i32, found ?i32`). In no case may typechecked code crash LLVM module verification.
- **Actual (`luna-s1-wave17`)**:
  - `luna check w53_1b_opt_eq_crash.fl`: exit **`0`** (no errors!)
  - `luna build --opt-level 0 w53_1b_opt_eq_crash.fl`: exit **`1`** (LLVM ICE!):
    ```
    luna: error: CGU `pkg6_mod0_s0` direct LLVM-C emission failed: (emit-error sink "LLVM module verification failed (pre-opt): Both operands to ICmp instruction are not of the same type!
      %opt_teq = icmp eq i1 %opt_lt, i32 42
    Both operands to ICmp instruction are not of the same type!
      %eq = icmp eq i32 %opt_lp, i8 undef
    Both operands to ICmp instruction are not of the same type!
      %opt_teq2 = icmp eq i1 %opt_lt1, double 3.500000e+00
    Both operands to FCmp instruction are not of the same type!
      %feq = fcmp oeq double %opt_lp4, i8 undef
    ")
    ```
  - Same LLVM crash on `w53_2e_opt_eq_var_crash.fl` (`CHECK=0`, `BUILD0=1`: `%opt_teq = icmp eq i1 %opt_lt, i32 %load_1`).

## Formal Verification (Z3)
`tmp/formals/deep-audit/round-84a05d05/w53/verify_w53_soundness.py`:
- `[0187] Z3 SAT (LLVM IR ill-typed icmp on ?T == T): [lhs_ty = OptI32, rhs_ty = I32, wrapped_rhs = False]`

## Root Cause Analysis
1. In `compiler/fcu_elab/src/exprs.rs:23414-23438`, `elaborate_binary_expr` passes `r_exp = Some(?i32)` to `elaborate_expr(..., rhs, r_exp)`. For an unsuffixed literal (`42`, `3.5`) or variable (`x: i32`), `r_e` gets type `i32` / `f64` (NOT wrapped in `OptionalPresent`).
2. `check_binary_op_types` (`exprs.rs:23076`) calls `unify_expected(elab, r_ty, l_ty, span)?`. Because `T <: ?T` is permitted by `unify_expected` (optional injection subtyping), typechecking succeeds without error — **yet `elaborate_binary_expr` never calls `coerce_to_expected_wrapper` on `r_e`** before emitting `IntegerOp::Equal(l_e, r_e)`!
3. Consequently, `BodyIr` and IIR contain `ScalarCmp(l: ?i32, r: i32)` with mismatched operand types. `llvm_emit.rs:7753` checks only `lt` (`?i32`) and calls `emit_term_eq(ctx, l, r, ?i32)` (`llvm_emit.rs:9739-9767`), which runs `extractvalue` on the scalar `i32` / `double` `r` (producing `i32 42` / `i8 undef`) and emits ill-typed `icmp eq i1 %opt_lt, i32 42`.
4. Note also the reverse asymmetry: `42 == oi` enters `exprs.rs:23384-23393` (`is_unsuffixed_lit(lhs) && !is_unsuffixed_lit(rhs)`), elaborates `42` with `Some(?i32)` -> `l_ty = i32`, and then `unify_expected(r_ty = ?i32, l_ty = i32)` fails with `E2202: expected i32, found ?i32`!

## Recommended Fix
1. In `compiler/fcu_elab/src/exprs.rs::elaborate_binary_expr` (for `OwnedBinOp::Eq | OwnedBinOp::Ne`): if `l_ty` is `Optional(inner)` and `r_ty` is `inner` (or symmetrically `r_ty` is `Optional(inner)` and `l_ty` is `inner`, e.g., `42 == oi`), explicitly coerce the non-optional operand via `coerce_to_expected_wrapper` (`OptionalPresent`) so both operands have identical type `?T` (or emit a uniform `E2202` if implicit injection in `==` is not intended).
2. Add a defensive check/coercion in `fcu_iir/src/lower.rs::lower_cmp` (or IIR verifier) ensuring both operands of `IirOp::ScalarCmp` have matching physical representations before LLVM emission.
