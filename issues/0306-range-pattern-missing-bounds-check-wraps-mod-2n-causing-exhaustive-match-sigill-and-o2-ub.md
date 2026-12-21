# Issue 0306: Out-of-Range Integer Range Patterns Lack `E2238` Bounds Check, Causing Exhaustiveness/Codegen Split — Safe `match` Crashes with `SIGILL` at `-O0` and Returns Garbage UB at `-O2`

- **Severity**: Sev-0 (100%-safe code certified exhaustive by `pattern_automata` silently wraps bounds modulo `2^N` in `pat_ir`, falling off the end of an exhaustive `match` into LLVM `unreachable` -> `-O0` `SIGILL (132)` vs `-O2` UB divergence `232`, plus silent wrong-arm dispatch)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `e8c9a978`. Originally: Open on `luna-s1-upstream1` (`dev@6db02240`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/patterns.rs:2330-2545` (`elaborate_pattern` for `OwnedPatternKind::Range` parses arbitrary `i128` endpoints via `parse_int_pattern_literal`, passes unclamped `IntLit::Signed(v)` to `pattern_automata`, and emits untrimmed `TermKey::ValIntBig` typed as `scrutinee_ty` in `make_bound_lit` without any `E2238` target-type range check)
  - `compiler/pattern_automata` (clamps out-of-range bounds like `0..=300` on `u8` to `[0, 255]`, proving exhaustiveness)
  - `compiler/fcu_iir/src/llvm_emit.rs` (truncates `ValIntBig(300)` typed as `u8` to `44u8` and `ValIntBig(-1)` typed as `u8` to `255u8` in sequential `pat_ir` comparisons)

## Authoritative Specification
- `docs/type-system/primitives.md` & `docs/control-flow/pattern-matching.md`:
  - Integer literals and range-pattern bounds matching a fixed-width integer scrutinee (`u8`, `i8`, `u16`, etc.) MUST fit within the scrutinee type's value domain (otherwise reject at elaboration time with `E2238`).
  - Every `match` certified exhaustive by the compiler MUST NEVER fall through to unreachable code for any valid runtime value of the scrutinee type, and `-O0` / `-O2` MUST agree.

## Minimal Self-Contained Repro 1 (`w91_3c_range_exhaustive_sigill.fl` — Safe Exhaustive Match UB)
```flurry
^attrs.compilation.inline_never
fn test_u8_exhaustive_sigill(x: u8, y: u8) -> i32 {
    (x, y) match {
        (0..=300, not 1u8) => 7,
        (0..=300, 1u8) => 8,
    }
}

fn main() -> i32 {
    test_u8_exhaustive_sigill(100u8, 2u8)
}
```

## Minimal Self-Contained Repro 2 (`w91_3b_range_pattern_oob_wrap.fl` — Silent Misdispatch)
```flurry
^attrs.compilation.inline_never
fn test_u8_not_neg_range(x: u8) -> i32 {
    x match {
        -1..=10 => 2,
        not (-1..=10) => 1,
    }
}

^attrs.compilation.inline_never
fn test_u8_oob_hi(x: u8) -> i32 {
    x match {
        0..=300 => 1,
        not (0..=300) => 99,
    }
}

fn main() -> i32 {
    let a = test_u8_not_neg_range(5u8);
    let b = test_u8_oob_hi(100u8);
    a * 100 + b
}
```

## Exact Expected vs Actual Output (`luna-s1-upstream1`, `dev@6db02240`)
- **Repro 1 (`w91_3c_range_exhaustive_sigill.fl`)**:
  - `luna-s1-upstream1 check`: **exit `0`** (no `E2238` error; certified 100% exhaustive!)
  - `--opt-level 0` execution: **exit `132` (`Illegal instruction` / `SIGILL`)**!
  - `--opt-level 2` execution: **exit `232`** (**O0-vs-O2 miscompilation / LLVM `unreachable` UB**)!
  - **Expected**: Reject `300` as out of range for `u8` (`E2238`) at `luna check` time.
- **Repro 2 (`w91_3b_range_pattern_oob_wrap.fl`)**:
  - `luna-s1-upstream1 check`: **exit `0`**
  - `--opt-level 0` & `--opt-level 2` execution: **exit `199`** (`a = 1` instead of `2` because `-1` wrapped to `255u8`, making `x >= 255 && x <= 10` always false; `b = 99` instead of `1` because `300` wrapped to `44u8`, so `100 <= 44` is false!).
  - **Expected**: Reject `-1` and `300` as out of range for `u8` (`E2238`) at `luna check` time.

## Root Cause Analysis
1. In `compiler/fcu_elab/src/patterns.rs:2331-2358`, `OwnedPatternKind::Range` parses literal endpoints into raw `i128` values (`lo`, `hi`) without validating them against `scrutinee_ty`'s `[min, max]` integer bounds (`u8`: `[0, 255]`, `i8`: `[-128, 127]`, etc.).
2. `pattern_automata` (`PaPattern::IntRange`) clamps `[0, 300]` against the `u8` domain `[0, 255]`, concluding that `(0..=300, not 1u8) | (0..=300, 1u8)` covers 100% of `u8 x u8` and authorizes LLVM to emit `unreachable` as the fallthrough default.
3. Because the arm contains a `not` pattern, elaboration lowers the `match` via sequential `pat_ir` (`structural_exact = false`). In `patterns.rs:2439-2538`, `make_bound_lit` interns `ValIntBig(300)` / `ValIntBig(-1)` typed as `u8`. LLVM lowers `ValIntBig(300): u8` as `i8 44` (`300 mod 256`) and `ValIntBig(-1): u8` as `i8 255`.
4. At runtime for `(100u8, 2u8)`, `100 <= 44` is false in BOTH arms, jumping directly into LLVM `unreachable` (`SIGILL` at `-O0`, undefined return value `232` at `-O2`).
5. **Fix**: Validate both integer literal patterns and range-pattern bounds (`lo`, `hi`, including exclusive `hi == min` / `hi > max + 1` edge cases) against `scrutinee_ty`'s signed/unsigned bit-width range in `fcu_elab/src/patterns.rs` and emit `E2238` when out of bounds.

## Formal Verification (`verify_w91_soundness.py`)
- **SAT (bug — `0..=300` on `u8`)**: `x = 61` (and any `45 <= x <= 255`) is covered by `pattern_automata` (`0 <= x <= 255`) but rejected by wrapped `pat_ir` (`0 <= x <= 44`), proving exhaustiveness unsoundness.
- **SAT (bug — `-1..=10` on `u8`)**: `x = 0` (and any `0 <= x <= 10`) fails `x >= 255 && x <= 10`.
- **UNSAT (fix)**: Enforcing `E2238` bounds (`lo, hi in [min(T), max(T)]`) makes `pa_matches(x) == pat_ir_matches(x)` for all `x in T`.
