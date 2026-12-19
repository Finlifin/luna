# Issue 0230 · `arith_prover` `UnaryConvOp::PrimitiveConvert` to float/non-integer falls back to `Interval::TOP`, retaining exact integer `LinExpr` -> `ex falso` (`asserts false`, `ensures`, div-by-0, `willreturn` O2 infinite-loop deletion)

- **Severity**: Sev-0 (Soundness Breach — `verified fn` proves `false`, elides `asserts false` & `ensures`, accepts 100%-safe div-by-zero traps, and emits contradictory `noreturn` + `willreturn memory(none)` deleting an infinite loop at `-O2`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `6a5e5ea9`. Originally: Open (reproduced on `luna-s1-wave18` / `dev@ba924ba9`)
- **Affected Subsystem**: `compiler/fcu_verify/src/arith_prover.rs:1653-1655, 1902-1922, 1986-1990, 2081-2142`
- **Authoritative Spec**:
  - `docs/program-verification/safety.md` §`verified` (L48-65): verified functions must discharge `asserts`, `ensures`, `decreases`, and arithmetic safety soundly.
  - `docs/resource-management/runtime-purity.md` §正式定义 (L25, L188-201): `P5` guarantees finite completion and zero traps; non-terminating calls must never be deleted.

---

## Root Cause Analysis

In [`compiler/fcu_verify/src/arith_prover.rs:1653-1655`](../compiler/fcu_verify/src/arith_prover.rs#L1653-L1655), `eval_expr_arith_mapped` computes the target type's safe arithmetic domain with an unsound `Interval::TOP` fallback:
```rust
let expr_ty = body.ty(expr).core;
let ty_dom = primitive_int_domain(fcu, expr_ty).unwrap_or(Interval::TOP);
let safe_dom = primitive_safe_arith_domain(fcu, expr_ty).unwrap_or(ty_dom);
```
Then, in [`arith_prover.rs:1902-1922`](../compiler/fcu_verify/src/arith_prover.rs#L1902-L1922), `ExprView::UnaryConv` handles `UnaryConvOp::PrimitiveConvert` (used by `.as(f64)`, `.as(f32)`, etc.) by checking only `inner.interval.is_subset_of(safe_dom)`:
```rust
ExprView::UnaryConv { op, operand } => match op {
    UnaryConvOp::PrimitiveConvert
    | UnaryConvOp::ComptimeIntegerConvert
    | UnaryConvOp::IntegerRepresentation
    | UnaryConvOp::NewtypeConvert
    | UnaryConvOp::Snapshot => {
        let inner = eval_expr_arith_mapped(fcu, body, env, operand, mode, local_offset);
        if inner.interval.is_subset_of(safe_dom) {
            ArithVal {
                interval: inner.interval.intersect(ty_dom),
                lin: inner.lin,
                ...
```
When `expr_ty` is a **floating-point type** (`f64`, `f32`, `f16`, `bf16`) — or any non-integer primitive (`bool`, `char`, `BitVec(N)`) — `primitive_int_domain` and `primitive_safe_arith_domain` both return `None`, so `safe_dom` becomes **`Interval::TOP`**.

Consequently:
1. `inner.interval.is_subset_of(Interval::TOP)` is **trivially `true`** for every integer operand `a`.
2. `a.as(f64)` and `a.as(f32)` **retain the exact integer `LinExpr` and `Interval` of `a`**, silently discarding IEEE-754 rounding!
3. When two distinct integers that round to the same IEEE-754 float (e.g., `9007199254740992u64` and `9007199254740993u64` in `f64`, or `16777216i32` and `16777217i32` in `f32`) are compared via `ScalarEq` (`a.as(f64) == b.as(f64)`), `extract_cmp` (`arith_prover.rs:1986`) treats `ScalarEq` as an integer comparison and `eval_cmp_predicate_mapped` proves `a.as(f64) == b.as(f64)` is **`Some(false)`**.
4. In `if a.as(f64) == b.as(f64) { ... }`, the **reachable** `then` branch is marked **`env.unreachable = true`**, collapsing soundness via *ex falso quodlibet* (`eval_bool_predicate`, `prove_measures_well_founded`, and `prove_lex_strict_decrease` all return `true` when `env.unreachable`!).

---

## Z3 Formal Proof

Script: `tmp/formals/deep-audit/round-84a05d05/w73_wave13/verify_w73_soundness.py` (`proof_0230_float_conv_rounding`)
```text
=== [Proof 0230] IEEE-754 Float Cast Rounding vs arith_prover Exact Int Model ===
  [u64 -> f64] SAT counterexample: a=14438774816248937945, b=14438774816248939067 (a != b, f64(a) == f64(b))
  [i32 -> f32] SAT counterexample: x=-275212864, y=-275212860 (x != y, f32(x) == f32(y))
  => arith_prover marks reachable `if a.as(f64) == b.as(f64)` UNREACHABLE (False -> anything).
```

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: `verified fn` + `P5` Elides `asserts false` and Violates `ensures r > 100i64` (`w73_1_float_conv.fl` & `w73_14_f32_conv.fl`)
```flurry
^attrs.purity.p5
pub verified fn float_cast_proves_false() -> r: i64
    where ensures r > 100i64
{
    let a: u64 = 9007199254740992u64;
    let b: u64 = 9007199254740993u64;
    if a.as(f64) == b.as(f64) {
        asserts false;
        return 0i64;
    }
    200i64
}

pub fn main() -> i32 {
    let r = float_cast_proves_false();
    if r == 0i64 { 7i32 } else { 0i32 }
}
```
- **Expected**: `luna check` rejects `asserts false` and `ensures r > 100i64` with `E7504`.
- **Actual (`luna-s1-wave18`)**:
  - `luna check`: **`CHECK_RC=0`** (0 diagnostics!)
  - `-O0` & `-O2` execution: **`O0_RC=7 | O2_RC=7`** (`asserts false` is elided via `flow_elisions` and `float_cast_proves_false()` returns `0`, violating `ensures r > 100i64`!).
  - Identical failure for `i32 -> f32` (`16777216i32.as(f32) == 16777217i32.as(f32)` in `w73_14_f32_conv.fl`: **`CHECK_RC=0`**, **`O0_RC=7 | O2_RC=7`**).

### Repro 2: `verified fn` + `P5` Accepts Unconditional Division by Zero (`w73_6_float_conv_div0.fl`)
```flurry
^attrs.purity.p5
pub verified fn float_cast_div0() -> i64 {
    let a: u64 = 9007199254740992u64;
    let b: u64 = 9007199254740993u64;
    let d: i64 = 0i64;
    if a.as(f64) == b.as(f64) {
        return 100i64 / d;
    }
    42i64
}

pub fn main() -> i32 {
    let r = float_cast_div0();
    if r == 42i64 { 0i32 } else { 7i32 }
}
```
- **Expected**: `luna check` rejects `100i64 / d` with `E7503` (constant division by zero) and `E7501` (`P5` forbids traps).
- **Actual (`luna-s1-wave18`)**:
  - `luna check`: **`CHECK_RC=0`** (0 diagnostics!)
  - `-O0` & `-O2` execution: **`O0_RC=132 (SIGILL core dump) | O2_RC=132 (SIGILL core dump)`**.

### Repro 3: `verified fn` + `P5` Infinite Loop Emits `noreturn` + `willreturn memory(none)` -> `-O2` Deletes Loop (`w73_13_float_conv_inf.fl`)
```flurry
^attrs.purity.p5
pub verified fn float_cast_inf() -> i64 {
    let a: u64 = 9007199254740992u64;
    let b: u64 = 9007199254740993u64;
    if a.as(f64) == b.as(f64) {
        while true {
            decreases 0i64;
        }
    }
    42i64
}

pub fn call_inf() -> i32 {
    let _ = float_cast_inf();
    7i32
}

pub fn main() -> i32 {
    call_inf()
}
```
- **Expected**: `luna check` rejects `decreases 0i64` with `E7504` and `P5` with `E7501`; both `-O0` and `-O2` diverge.
- **Actual (`luna-s1-wave18`)**:
  - `luna check`: **`CHECK_RC=0`** (0 diagnostics!)
  - `luna dump --emit llvm --opt-level 2`:
    ```llvm
    ; Function Attrs: mustprogress nofree norecurse noreturn nosync nounwind willreturn memory(none)
    define fastcc noundef i64 @_FL3FP21_w73_13_float_conv_infN14_float_cast_inf...() local_unnamed_addr #0
    define noundef i32 @main() local_unnamed_addr #1 {
      ret i32 7
    }
    ```
  - `-O0` execution: **`O0_RC=124` (hangs indefinitely / timeout)**
  - `-O2` execution: **`O2_RC=7` (LLVM deletes the infinite loop because of `willreturn memory(none)`)**!

---

## Recommended Fix

1. In `compiler/fcu_verify/src/arith_prover.rs` (`eval_expr_arith_mapped` for `ExprView::UnaryConv`):
   - Require `let Some(dst_safe_dom) = primitive_safe_arith_domain(fcu, expr_ty)` AND `primitive_int_domain(fcu, body.ty(operand).core).is_some()` before preserving `inner.interval` / `inner.lin` across `PrimitiveConvert` / `ComptimeIntegerConvert` / `IntegerRepresentation` / `NewtypeConvert`.
   - When either the source or target type is non-integer (`f16`/`bf16`/`f32`/`f64`/`bool`/`char`/`BitVec`), return `ArithVal::unknown_with_domain(ty_dom)` (`lin = None`).
2. In `extract_cmp` / `eval_cmp_predicate_mapped` (`arith_prover.rs:1986-2142`):
   - Guard `ScalarEq` / `ScalarLt` / `ScalarLe` / `ScalarGt` / `ScalarGe` so integer linear/interval comparison (and reflexivity `left == right`!) is ONLY applied when operand types are primitive integers (or `bool` for `Eq`/`Ne`), NEVER IEEE-754 floats (where `NaN == NaN` is `false` and `!(x < y)` does NOT imply `x >= y`).
