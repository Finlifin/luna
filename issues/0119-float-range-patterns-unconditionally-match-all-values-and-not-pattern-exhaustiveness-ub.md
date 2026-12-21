# Issue 0119: Float Range Patterns Lower to Wildcard (Unconditionally Matching All Floats & NaN), Suppress NaN Exhaustiveness, and `not` Patterns Emit `PaPattern::Wild` Causing Exhaustiveness Bypass & O0/O2 UB

- **Severity**: Sev-0 (Silent Runtime Miscompilation + Exhaustiveness Soundness Failure + O0-vs-O2 UB Divergence)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `sound/fixes@24530a89` / `luna-s1-w34`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/patterns.rs:1796-2023` (`OwnedPatternKind::Range` — omits `f16`/`f32`/`f64`, parses only integer/char bounds, and silently lowers any unparsed range to `elab.body.pat_wild(span)`!)
  - `compiler/fcu_elab/src/patterns.rs:2058-2095` (`OwnedPatternKind::Not` — emits `PaPattern::Wild` for exhaustiveness checking, treating `not p` as unconditionally exhaustive!)
  - `compiler/fcu_elab/src/patterns.rs:2971-2989` (`compile_match_plan_opts` — silently swallows `pattern_automata::CompileError::TypeMismatch` and skips `E2301`/`E2304`!)

## Authoritative `docs/` Citation

- [`docs/control-flow/pattern-matching/index.md`](../docs/control-flow/pattern-matching/index.md#L83-L96):
  > 范围模式支持 f32 和 f64，并使用与普通比较表达式一致的有序比较。`lower..upper` 要求 `lower <= value and value < upper`，`lower..=upper` 的上界改为 `value <= upper`；单侧范围只检查所写的一侧。主语或被检查的端点为 NaN 时，相应比较失败。右开上界不能实现为 `not (upper <= value)`，因为 NaN 下两者不同。正负零按比较规则相等，无穷值仍受开闭边界约束。
  >
  > `0.0` 与 `-0.0` 匹配，`1.0` 与 `Float.NaN` 不匹配。… 取反反转完整匹配结果，因此 `not (0.0..1.0)` 会接纳 NaN；嵌套取反逐层执行。仅用 `..0.0` 与 `0.0..` 不能覆盖浮点域，NaN 仍未匹配。

## Minimal Self-Contained Repros

### Repro 1 — ALL Float Range Patterns Match Out-of-Range Values (`999.0`, `-5.0`, `NaN`) Unconditionally (`nan5_float_range_999.fl`, `nan6_float_range_neg5.fl`, `nan2_closed_range_with_wildcard.fl`)

```flurry
fn check_f(x: f64) -> i32 {
    x match {
        0.0..=1.0 => 10,
        _ => 99,
    }
}
pub fn main() -> i32 {
    check_f(999.0)
}
```

### Repro 2 — `not (0.0..1.0)` Rejects `NaN` (Direct Inversion of Spec) (`nan4_negated_range.fl`)

```flurry
fn check_f(x: f64) -> i32 {
    x match {
        not (0.0..1.0) => 42,
        _ => 99,
    }
}
pub fn main() -> i32 {
    let z: f64 = 0.0;
    check_f(z / z)
}
```

### Repro 3 — Non-Exhaustive Float Range Match Missing `NaN` Falsely Passes `luna check` (`ex1_f64_missing_nan.fl`, `nan3_f32_missing_nan.fl`)

```flurry
fn check_f(x: f64) -> i32 {
    x match {
        ..0.0 => 10,
        0.0.. => 20,
    }
}
pub fn main() -> i32 {
    let z: f64 = 0.0;
    check_f(z / z)
}
```

### Repro 4 — `not 1` Without Fallback Falsely Passes Exhaustiveness, Hits `SIGILL` at O0, Miscompiles to `10` at O2 (`not_ex1.fl`)

```flurry
fn f(x: i32) -> i32 {
    x match {
        not 1 => 10,
    }
}
fn main() -> i32 { f(1) }
```

## Expected vs Actual Output

Commands executed with `tmp/formals/deep-audit/luna-current` (`sound/fixes@24530a89`, `--sysroot tmp/formals/deep-audit/library-s1-w34`):

| Repro | Expected | Actual (`check` / `O0` / `O2`) |
|---|---|---|
| `nan5_float_range_999.fl` (`999.0` vs `0.0..=1.0`) | `O0=99`, `O2=99` | **`O0=10`, `O2=10`** (matches `0.0..=1.0` with zero `fcmp`!) |
| `nan6_float_range_neg5.fl` (`-5.0` vs `0.0..1.0`) | `O0=99`, `O2=99` | **`O0=10`, `O2=10`** |
| `nan1_range_with_wildcard.fl` (`NaN` vs `..0.0`, `0.0..`, `_`) | `O0=99`, `O2=99` | **`O0=10`, `O2=10`** |
| `nan2_closed_range_with_wildcard.fl` (`NaN` vs `0.0..=1.0`, `..0.0`, `1.0..`, `_`) | `O0=99`, `O2=99` | **`O0=10`, `O2=10`** (LLVM IR emits `arm_test_1: br label %match_merge_0` with zero `fcmp`) |
| `nan4_negated_range.fl` (`NaN` vs `not (0.0..1.0)`, `_`) | `O0=42`, `O2=42` | **`O0=99`, `O2=99`** (exact negation of spec!) |
| `ex1_f64_missing_nan.fl` (`f64` missing `NaN`) | `luna check` error `E2301` (`missing pattern NaN`) | **`luna check` exit 0** (false accept!) |
| `nan3_f32_missing_nan.fl` (`f32` missing `NaN`) | `luna check` error `E2301` (`missing pattern NaN`) | **`luna check` exit 0** (false accept!) |
| `not_ex1.fl` (`x match { not 1 => 10 }` called with `1`) | `luna check` error `E2301` (`missing pattern 1`) | **`luna check` exit 0**, **`O0=132` (`SIGILL` — LLVM `unreachable`)**, **`O2=10`** (UB miscompilation!) |

## Formal Z3 Proof

Verified via `python3 tmp/formals/deep-audit/round-84a05d05/verify_w20_soundness.py` (IEEE-754 `Float64` + 32-bit `BitVec` SMT):
- `[PASS 1]` `0.0..=1.0` divergence witness: `x = NaN` (and `999.0`, `-5.0`): `spec = False`, `luna = True`.
- `[PASS 2]` `..0.0 | 0.0..` non-exhaustiveness witness: `x = NaN` (`isNaN = True`).
- `[PASS 3]` `not (0.0..1.0)` on `NaN`: `spec = True`, `luna = False`.
- `[PASS 4]` `not 1` exhaustiveness witness: `xi = 1` (uncovered, leading to `unreachable` UB).

## Root Cause Analysis

Three compounding defects in `compiler/fcu_elab/src/patterns.rs`:

1. **Float range patterns are completely unimplemented in `fcu_elab/src/patterns.rs:1796-2010` and fall back to `PatView::Wild`**:
   - `is_builtin_scalar_range` (lines 1801-1820) only lists integer primitives and `Primitive::Char`, omitting `Primitive::F16 | Primitive::F32 | Primitive::F64`.
   - `parse_int` (lines 1837-1868) only parses integer and char literals, returning `None` for float literals (`OwnedLit::Float`).
   - Because `f32`/`f64` do not implement `RangePatternView` and `lo.is_none() && hi.is_none()`:
     - Line 1927 builds a bogus `PaPattern::EnumVariant { tag: "range:..." }` instead of `PaPattern::FloatRange` (even though `compiler/pattern_automata/src/pattern.rs:1456` already implements `PaPattern::FloatRange` and `FloatInterval::first_uncovered_or_nan`!).
     - **Line 2008 emits `elab.body.pat_wild(span)` (`PatView::Wild`)**, silently making every float range pattern unconditionally match every float value at runtime!
   - When wrapped in `not (0.0..1.0)` (`patterns.rs:2058-2094`), the inner `PatView::Wild` always matches `=> false`, causing `not (0.0..1.0)` to always evaluate to `false` (rejecting `NaN`, `999.0`, and every other float).

2. **`compile_match_plan_opts` (`patterns.rs:2976`) silently swallows `CompileError::TypeMismatch`**:
   - When `PaPattern::EnumVariant { tag: "range:..." }` is checked against `TypeDesc::Float(F64)`, `pattern_automata::compile_arms` returns `Err(CompileError::TypeMismatch { .. })`.
   - Line 2976 explicitly suppresses diagnostics for `CompileError::TypeMismatch` and returns `MatchPlanIdx::NONE`, completely disabling exhaustiveness checking (`E2301`) for float range matches.

3. **`OwnedPatternKind::Not` (`patterns.rs:2058-2094`) passes `PaPattern::Wild` to `pattern_automata`**:
   - Line 2093 returns `Ok(ElabPattern::approx(elab.body.pat_guard(bind, cond, span), PaPattern::Wild))`.
   - Because `pattern_automata` sees `PaPattern::Wild` with no guard flag on the `PaMatchArm`, `not 1` is falsely certified as covering the entire domain (`is_exhaustive = true`)!
   - Codegen then emits LLVM `unreachable` for the match fallback branch, causing `SIGILL` at `-O0` and UB miscompilation (`10`) at `-O2`.

## Recommended Fix

1. **Support `Primitive::F16 | Primitive::F32 | Primitive::F64` in `OwnedPatternKind::Range` (`fcu_elab/src/patterns.rs:1796-2023`)**:
   - Parse float endpoints (and evaluate general runtime/computed endpoint expressions once in source order per `docs/control-flow/pattern-matching/index.md:96`).
   - Emit ordered float comparisons (`>=` for lower bound, `<=` for inclusive upper bound, `<` for exclusive upper bound — never negated comparisons so `NaN` always fails).
   - For constant float bounds, emit `PaPattern::FloatRange { start, end }` (which `pattern_automata` already supports, including NaN non-exhaustiveness detection!).
   - Never fall back to `PatView::Wild` for an unparsed range pattern: emit a compile error if the range cannot be elaborated.
2. **Fix `OwnedPatternKind::Not` (`patterns.rs:2058-2095`)**:
   - Lower `not p` to a true negated `PaPattern` (or `PaPattern::Not` / complement over the domain) in `pattern_automata` so `not 1` reports missing witness `1` and `0.0..1.0` + `not (0.0..1.0)` is proven exhaustive (including `NaN`), instead of passing `PaPattern::Wild`.
3. **Never silently drop exhaustiveness on `CompileError::TypeMismatch` (`patterns.rs:2976`)** when not in a speculative probe / symbolic fallback; surface an error or fix the `PaPattern` mismatch instead of returning `MatchPlanIdx::NONE` with exit 0.
