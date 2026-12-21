# Issue 0314: Comptime `eval_scalar_eq_val` & `val_structural_eq` Short-Circuit Handle Identity `left == right` to `true`, Making `NaN == NaN` Evaluate to `true` Inside Optionals and Tuples

- **Severity**: Sev-1 (Silent comptime-vs-runtime semantic contradiction on IEEE-754 `NaN` equality inside `?f64`, `?f32`, tuples, structs, enums, and lists)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: Open on `luna-s1-upstream1` (`dev@6db02240`)
- **Affected Subsystem**:
  - `compiler/comptime_vm/src/val_ops.rs:791-818` (`eval_scalar_eq_val` returns `Ok(ComptimeVal::TRUE)` when `left == right` for any arena handle other than bare `f64`/`f32`/`f16`/`bf16`)
  - `compiler/comptime_vm/src/val_ops.rs:896-898` (`val_structural_eq` likewise short-circuits `if left == right { return Ok(ComptimeVal::TRUE); }`)

## Authoritative Specification
- `docs/type-system/primitives.md` & IEEE 754-2008 §5.11 & `docs/comptime/index.md`:
  - IEEE-754 `NaN` is never equal to itself (`NaN == NaN` is `false`), and structural equality of compound values (`?f64`, `(f64, i32)`, etc.) MUST propagate element-wise equality so `Some(NaN) == Some(NaN)` and `(NaN, 1) == (NaN, 1)` evaluate to `false` identically in both comptime and runtime.

## Minimal Self-Contained Repro (`w93_12_ct_nan_eq.fl`)
```flurry
pure comptime fn ct_opt_nan_eq() -> bool {
    let nan: f64 = 0.0f64 / 0.0f64;
    let opt: ?f64 = nan;
    opt == opt
}

pure comptime fn ct_tup_nan_eq() -> bool {
    let nan: f64 = 0.0f64 / 0.0f64;
    let t = (nan, 1i32);
    t == t
}

fn rt_opt_nan_eq(x: f64) -> bool {
    let opt: ?f64 = x;
    opt == opt
}

const CT_OPT: bool = ct_opt_nan_eq();
const CT_TUP: bool = ct_tup_nan_eq();

fn main() -> i32 {
    let rt_opt = rt_opt_nan_eq(0.0f64 / 0.0f64);
    var code: i32 = 0;
    if CT_OPT { code = code + 1; }
    if CT_TUP { code = code + 2; }
    if rt_opt { code = code + 4; }
    code
}
```

## Exact Expected vs Actual Output (`luna-s1-upstream1`, `dev@6db02240`)
- **Expected**: `CT_OPT == false`, `CT_TUP == false`, `rt_opt == false` -> exit `0` at `-O0` and `-O2`.
- **Actual**: `luna check` exit `0`, **`-O0` exit `3`, `-O2` exit `3`**:
  - `CT_OPT == true` (WRONG!)
  - `CT_TUP == true` (WRONG!)
  - `rt_opt == false` (RIGHT!)

## Root Cause Analysis
1. In `compiler/comptime_vm/src/val_ops.rs:791-818`:
   ```rust
   if left == right {
       if let Some((NarrowKind::F32, bits)) = left.as_narrow() { ... }
       if let Some((NarrowKind::F16, bits)) = left.as_narrow() { ... }
       if let Some((NarrowKind::Bf16, bits)) = left.as_narrow() { ... }
       if let Some(t) = left.as_term() { ... }
       return Ok(ComptimeVal::TRUE);
   }
   ```
   When comparing a compound `ComptimeVal` with itself (`opt == opt`, `t == t`, `arr == arr`, `s == s`), both operands share the same arena handle (`left == right`). The fast path only guards bare `f64`/`f32`/`f16`/`bf16` scalars and immediately returns `ComptimeVal::TRUE` for every `ArenaObj::Optional`, `ArenaObj::Tuple`, `ArenaObj::Nominal`, `ArenaObj::List`, `ArenaObj::ErrorResult`, and interned `TermData::ValOptional`/`ValTuple`/`ValNominal`!
2. `val_structural_eq` (`val_ops.rs:896`) repeats the same unsound `if left == right { return Ok(ComptimeVal::TRUE); }` shortcut on recursive calls.
3. **Fix**: Only short-circuit `left == right => TRUE` for scalar non-float representations (integers, bools, chars, symbols, strings, unit, `Type`), or track a `contains_float` bit; otherwise recurse into compound elements with `eval_scalar_eq_val` so IEEE `NaN` payloads always evaluate `NaN == NaN` to `false`.

## Formal Verification (`verify_w93_soundness.py`)
- **SAT (bug)**: With Z3 `FPSort(Float64)`, `fpIsNaN(f) && same_handle=True` yields `spec_opt_eq = False` vs `buggy_opt_eq = True`.
- **UNSAT (fix)**: Recursing into compound payloads without pointer-identity reflexivity restores exact IEEE-754 parity with runtime.
