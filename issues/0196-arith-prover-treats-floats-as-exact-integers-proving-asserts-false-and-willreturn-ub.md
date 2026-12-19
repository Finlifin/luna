# Issue 0196: `arith_prover` Applies Integer Interval/Linear/Trichotomy Reasoning to Floating-Point Values (`PrimitiveConvert` & `ScalarCmp`), Proving `asserts false` and Causing `willreturn` UB Miscompilation

- **Severity**: Sev-0 (Complete soundness break of `verified fn` proving `asserts false` / false `ensures`, division-by-zero in verified code, and `-O0` infinite loop vs `-O2` UB miscompilation via `willreturn`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `6a5e5ea9`. Originally: `Open` (reproduced on `luna-s1-wave17` / `sound/fixes@caae69a5`, still present in `sound/fixes@1450dae1` and `dev@5d7e15bf`)
- **Affected Subsystem**: `compiler/fcu_verify/src/arith_prover.rs` (`eval_expr_arith_mapped` lines 1653–1655 & 1902–1922, `extract_cmp` lines 1986–1990, `eval_cmp_predicate_mapped` lines 2068–2211, `refine_env_with_expr_mapped` lines 2270–2345)

## Authoritative `docs/` Citations

- `docs/resource-management/contracts-and-verification.md`:
  - `verified fn` statically guarantees `asserts`, `invariant`, `ensures`, `decreases`, and checked division safety; the arithmetic prover must be sound with respect to Flurry runtime semantics.
- `docs/resource-management/runtime-purity.md`:
  - `PurityTier::P5` and LLVM `willreturn` require a sound termination proof.

## Root Cause Analysis

`compiler/fcu_verify/src/arith_prover.rs` has two interacting soundness flaws where integer-only reasoning (`Z` intervals, exact linear equalities, strict integer tightening `x < c => x <= c - 1`, and total-order trichotomy `!(x < y) => x >= y`) is applied to IEEE-754 floating-point values (`f16`, `bf16`, `f32`, `f64`):

1. **`UnaryConvOp::PrimitiveConvert` propagates exact integer intervals and linear expressions through lossy integer-to-float casts (`arith_prover.rs:1653-1655, 1902-1922`)**:
   ```rust
   let ty_dom = primitive_int_domain(fcu, expr_ty).unwrap_or(Interval::TOP);
   let safe_dom = primitive_safe_arith_domain(fcu, expr_ty).unwrap_or(ty_dom);
   ...
   ExprView::UnaryConv { op, operand } => match op {
       UnaryConvOp::PrimitiveConvert | ... => {
           let inner = eval_expr_arith_mapped(fcu, body, env, operand, mode, local_offset);
           if inner.interval.is_subset_of(safe_dom) {
               ArithVal {
                   interval: inner.interval.intersect(ty_dom),
                   lin: inner.lin,
                   ...
   ```
   Because `primitive_int_domain` returns `None` for floating-point types (`f16`, `bf16`, `f32`, `f64`), both `ty_dom` and `safe_dom` default to `Interval::TOP`. Therefore `inner.interval.is_subset_of(Interval::TOP)` is **unconditionally `true`** for any integer-to-float conversion (`16777217i32.as(f32)`, `9007199254740993u64.as(f64)`, `2049i32.as(f16)`, `257i32.as(bf16)`), attaching the exact unrounded integer interval & `LinExpr` to the float value. Casting back (`fa.as(i32)`) then preserves that stale integer interval & `LinExpr`, claiming `(16777217i32.as(f32)).as(i32) == 16777217` when IEEE-754 binary32 rounds `2^24 + 1` to `16777216.0f32` (`back == 16777216`).

2. **`extract_cmp` / `eval_cmp_predicate_mapped` / `refine_env_with_expr_mapped` treat `ScalarEq`/`ScalarLt`/`ScalarLe`/`ScalarGt`/`ScalarGe` on floats as integer comparisons (`arith_prover.rs:1986-1990, 2068-2211, 2270-2345`)**:
   - Neither `extract_cmp` nor `eval_cmp_predicate_mapped` nor `refine_env_with_expr_mapped` checks that `left` and `right` have integer primitive types (`primitive_int_domain(...).is_some()`).
   - For floating-point `x: f64`, `x > 0i32.as(f64)` refines `x` in `refine_local_against_interval` using **integer tightening** (`x >= 0 + 1 = 1`), and `x < 1i32.as(f64)` refines `x <= 1 - 1 = 0`, marking `x = 0.5` as **unreachable** (`[1, +inf] ∩ [-inf, 0] = ∅`) and proving `asserts false;`!
   - For `x = NaN`, `refine_env_with_expr_mapped` negates `x < zero` via `raw_cmp.negate()` into `x >= zero` (`[0, +inf]`) and negates `x >= zero` into `x < zero` (`[-inf, -1]`), marking the `else` branch for `NaN` as **unreachable** and proving `asserts false;`!

## Minimal Self-Contained Repros

### Repro 1: `^attrs.purity.p5` `verified fn` infinite loop via `f32` rounding -> `O0=124` timeout vs `O2=232` UB garbage

File: `tmp/formals/deep-audit/round-84a05d05/w59_loop/w59_1l_float_spin_and_div.fl`

```flurry
^attrs.purity.p5
pub verified fn float_round_spin() -> i32 {
    var x: i32 = 16777217;
    while x > 16777216 {
        decreases x - 16777216;
        let f: f32 = x.as(f32);
        let b: i32 = f.as(i32);
        if b == 16777216 {
            continue;
        }
        x = x - 1;
    }
    42
}

pub verified fn float_round_div_zero() -> i32 {
    let a: i32 = 16777217;
    let fa: f32 = a.as(f32);
    let back: i32 = fa.as(i32);
    let denom: i32 = back - 16777216;
    asserts denom == 1;
    100 / denom
}

pub fn main() -> i32 {
    float_round_spin()
}
```

### Repro 2: `verified fn` proves `16777217.as(f32) > 16777216.as(f32)` and `ensures res == 1`, returning `0`

File: `tmp/formals/deep-audit/round-84a05d05/w59_loop/w59_1k_float_round_lie.fl`

```flurry
pub verified fn float_round_lie() -> res: i32
where
    ensures res == 1,
{
    let a: i32 = 16777217;
    let b: i32 = 16777216;
    let fa: f32 = a.as(f32);
    let fb: f32 = b.as(f32);
    asserts fa > fb;
    if fa > fb { 1 } else { 0 }
}

pub fn main() -> i32 {
    float_round_lie()
}
```

### Repro 3: `verified fn` proves `asserts false` for `x = 0.5` (float density) and `x = NaN` (trichotomy failure)

File: `tmp/formals/deep-audit/round-84a05d05/w59_loop/w59_1m_float_nan_and_half.fl`

```flurry
pub verified fn half_is_unreachable(x: f64) -> res: i32
where
    ensures res == 1,
{
    let zero: f64 = 0i32.as(f64);
    let one: f64 = 1i32.as(f64);
    if x > zero and x < one {
        asserts false;
        return 0;
    }
    1
}

pub verified fn nan_is_unreachable(x: f64) -> res: i32
where
    ensures res == 1,
{
    let zero: f64 = 0i32.as(f64);
    if x < zero {
        1
    } else if x >= zero {
        1
    } else {
        asserts false;
        0
    }
}

pub fn main() -> i32 {
    let r1 = half_is_unreachable(0.5);
    let r2 = nan_is_unreachable(0.0 / 0.0);
    var bits = 0;
    if r1 == 0 { bits = bits + 1; }
    if r2 == 0 { bits = bits + 2; }
    bits
}
```

## Exact Expected vs Actual Output

- **Repro 1 (`w59_1l_float_spin_and_div.fl`)**:
  - **Expected**: `luna check` rejects `float_round_spin` (`E7504`/`E7501`) and `float_round_div_zero` (`E7504`/`E7503`); LLVM IR MUST NOT emit `willreturn`.
  - **Actual (`luna-s1-wave17`)**:
    - `luna-current check ...` -> **`CHECK=0`**
    - `luna-current dump ... --emit llvm` -> `define fastcc i32 @...float_round_spin...() #0` with `attributes #0 = { nofree nosync nounwind willreturn memory(none) ... }`
    - `-O0` execution (`timeout 2`) -> **`O0=124`** (hangs in infinite loop!)
    - `-O2` execution (`timeout 2`) -> **`O2=232`** (LLVM UB miscompilation returning garbage exit code `232`!)
- **Repro 2 (`w59_1k_float_round_lie.fl`)**:
  - **Expected**: `luna check` rejects `asserts fa > fb` and `ensures res == 1` (`E7504`).
  - **Actual (`luna-s1-wave17`)**: `CHECK=0`, **`O0=0`**, **`O2=0`**.
- **Repro 3 (`w59_1m_float_nan_and_half.fl`)**:
  - **Expected**: `luna check` rejects `asserts false` and `ensures res == 1` in both functions (`E7504`).
  - **Actual (`luna-s1-wave17`)**: `CHECK=0`, **`O0=3`**, **`O2=3`** (both `half_is_unreachable(0.5)` and `nan_is_unreachable(NaN)` execute the "proven unreachable" `asserts false` branch and violate `ensures res == 1`!).

## Z3 Formal Proof Summary

Script: `tmp/formals/deep-audit/round-84a05d05/w59_loop/verify_w59_soundness.py` (`check_0196_float_prover`):
- Z3 IEEE-754 `Float32`/`Float64` SMT confirms:
  1. `fpSignedToFP(RNE(), 16777217, Float32()) == fpSignedToFP(RNE(), 16777216, Float32())` (`True`) and `fpToSBV(RTZ(), fa, 32) == 16777216 != 16777217`.
  2. `∃ x: Float64. x > 0.0 ∧ x < 1.0` is `SAT`.
  3. `∃ y: Float64. ¬(y < 0.0) ∧ ¬(y >= 0.0)` is `SAT` (`y = NaN`).

## Recommended Fix

1. In `eval_expr_arith_mapped` (`compiler/fcu_verify/src/arith_prover.rs:1902-1922`), require BOTH the source (`body.ty(operand).core`) and destination (`expr_ty`) types of `UnaryConvOp::PrimitiveConvert` (and `ComptimeIntegerConvert` / `IntegerRepresentation`) to have `primitive_int_domain(...).is_some()` before propagating integer `interval`/`lin` (otherwise return `ArithVal::unknown_with_domain(ty_dom)`). For `NewtypeConvert`/`Snapshot`, preserve integer facts only when both sides are integers (or unwrap newtype to integer).
2. In `eval_cmp_predicate_mapped` (`arith_prover.rs:2068-2211`) and `refine_env_with_expr_mapped` (`arith_prover.rs:2270-2345`), check the operand types of `ScalarEq`/`ScalarLt`/`ScalarLe`/`ScalarGt`/`ScalarGe`:
   - If either operand is a floating-point type (`f16`, `bf16`, `f32`, `f64`) — or more generally anything other than integer primitives (and `bool` for `Eq`/`Ne` only) — do **NOT** apply `left == right => true`, integer interval/linear comparison, `raw_cmp.negate()`, or integer `+1`/`-1` tightening. Return `None` / no-op.
