# Issue 0161: Liskov Dual of `0158` — Trait `impl` Can Silently Omit or Weaken `ensures` Postconditions Declared on a `trait` Method (`O0/O2=99`)

- **Severity**: **High** (Behavioral subtyping / Liskov substitution violation on trait `ensures` postconditions — an `impl` of a `verified fn` trait method declaring `where ensures result > 0` compiles with exit code `0` while returning `-5` or `0`!)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` (reproduced on `sound/fixes@80d2b68e` / `luna-s1-w11`, `--sysroot library-s1-w11`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/pipeline.rs` (Wave 10 `0158` Step 2b checks `requires` behavioral subtyping `trait_requires => impl_requires`, but omits `ensures` behavioral subtyping `impl_ensures => trait_ensures`!)
  - `compiler/fcu_verify/src/flow_behavior.rs` (`verify_fn_body` checks only the `impl` method's own `contracts.postconditions`, never inheriting or verifying the trait declaration's `ensures` postconditions!)

---

## Authoritative Semantics

- **`docs/verification/index.md` & `docs/traits/index.md`**:
  - Behavioral subtyping (Liskov Substitution Principle) has two mandatory halves for `impl Trait for T`:
    1. **Preconditions (contravariant)**: `trait_requires => impl_requires` (fixed in Issue `0158`).
    2. **Postconditions (covariant)**: `impl_ensures => trait_ensures` — every implementation of a trait method declaring `where ensures P(result, params)` MUST guarantee `P` on every return path (whether by declaring equal/stronger `ensures` verified against its body, or by verifying its body directly against the trait's inherited `ensures`!).
  - Otherwise, a trait contract `verified fn get_pos(*self) -> result: i32 where ensures result > 0;` is vacuous: any `impl` can silently drop or weaken `ensures` and return `0` or `-5` via `T :- PosOut` or `dyn PosOut`!

---

## Minimal Self-Contained Repros

### Repro A: Trait `impl` Omits `ensures result > 0` and Returns `-5` (`check=0 | O0=99 | O2=99`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w38/so0158b_impl_weakens_ensures_direct_ret.fl`:

```flurry
trait PosOut {
    verified fn get_pos(*self) -> result: i32 where ensures result > 0;
}

struct Bad {}
impl PosOut for Bad {
    -- Omits `ensures result > 0` completely and returns `-5`!
    verified fn get_pos(*self) -> result: i32 { -5 }
}

verified fn main() -> i32 {
    var b = Bad {};
    let v = b.as(PosOut).get_pos();
    if v == -5 { 99 } else { 1 }
}
```

### Repro B: Trait `impl` Weakens `ensures result > 0` to `ensures result >= 0` and Returns `0` Through `dyn PosOut` (`check=0 | O0=99 | O2=99`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w38/so0158d_impl_weakens_ensures_ge0.fl`:

```flurry
trait PosOut {
    verified fn get_pos(*self) -> result: i32 where ensures result > 0;
}

struct Bad {}
impl PosOut for Bad {
    -- Weakens `ensures result > 0` to `ensures result >= 0` and returns `0`!
    verified fn get_pos(*self) -> result: i32 where ensures result >= 0 { 0 }
}

verified fn main() -> i32 {
    var b = Bad {};
    let d: dyn PosOut = b.ref.dyn(PosOut);
    let v = d.get_pos();
    if v == 0 { 99 } else { 1 }
}
```

(Also reproduced in `t6_verified_trait_ensures_div_zero.fl` where `Bad.get_pos` omits `ensures` and returns `0` via `dyn PosOut` -> **`check=0 | O0=99 | O2=99`**!)

---

## Expected vs Actual Output

### Expected
- Both Repro A (`so0158b`) and Repro B (`so0158d`) MUST be rejected at compile time (with `E2202` for weaker/missing `ensures` contract on `impl PosOut`, and/or `E7504` when `flow_behavior.rs` verifies `Bad.get_pos`'s body against `trait PosOut`'s inherited `ensures result > 0`!).

### Actual (on `luna-s1-w11` / `sound/fixes@80d2b68e`)
```text
so0158b_impl_weakens_ensures_direct_ret.fl: check=0 | O0=99 | O2=99
so0158d_impl_weakens_ensures_ge0.fl:        check=0 | O0=99 | O2=99
t6_verified_trait_ensures_div_zero.fl:      check=0 | O0=99 | O2=99
```

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w38/verify_w38_soundness.py`:
- **SAT (unsound)**: `res = 0`, `trait_ensures = (res > 0) = False`, `impl_ensures = (res >= 0) = True`, `impl_accepted = True` violates postcondition subtyping.
- **UNSAT (soundness restored)**: enforcing `impl_accepted => (impl_ensures => trait_ensures)` (and/or proving `trait_ensures` against the `impl` body in `flow_behavior.rs`) makes the violation unsatisfiable.

---

## Root Cause Analysis

1. Wave 10's `0158` fix in `compiler/fcu_elab/src/pipeline.rs` added Step 2b checking `impl_runtime_requires_implied_by_trait`, verifying only **preconditions** (`requires`), while ignoring `OwnedClauseConstraintKind::Ensures` on the trait method declaration!
2. In `compiler/fcu_verify/src/flow_behavior.rs`, `verify_fn_body` checks only `body.contracts.postconditions` of the `impl` method itself — it never fetches the corresponding trait declaration's contract-only `BodyIr` (`root = ExprId::NONE`, added in Wave 10 `0156`!) to also verify the `impl` body against the trait's `ensures` postconditions!

---

## Recommended Fix

1. **Enforce `ensures` behavioral subtyping across `fcu_elab` and `fcu_verify`**:
   - **In `compiler/fcu_verify/src/flow_behavior.rs`**: when verifying an `impl` method that implements a trait member `trait_decl`, also load `trait_decl`'s `contracts.postconditions` (substituting parameter/return local indices to the `impl` method's locals) and prove every trait `ensures` predicate on all return paths of the `impl` body (emitting `E7504` if the body violates the trait's `ensures`, even if the `impl` omitted or weakened `ensures`!).
   - **In `compiler/fcu_elab/src/pipeline.rs` (Step 2b)**: also check `ensures` conformance when an `impl` explicitly writes weaker `ensures` than the trait (or require `impl` `ensures` to imply `trait` `ensures`, matching `impl_runtime_requires_implied_by_trait` in reverse direction: `impl_ensures => trait_ensures`), emitting `E2202` on weakened `ensures`!
   - *(Note: verifying the `impl` body against inherited `trait_ensures` in `flow_behavior.rs` is especially clean because an `impl` that simply returns `42` without repeating `where ensures result > 0` can either inherit & prove `result > 0`, OR if Flurry requires explicit repetition, `pipeline.rs` rejects omission with `E2202` — either way, returning `-5` or `0` MUST be rejected!)*
2. **Regression tests**:
   - Negative tests rejecting `so0158b` (omitted `ensures`, returns `-5`) and `so0158d` (weakened `ensures result >= 0`, returns `0`).
   - Positive tests accepting an `impl` with equal (`ensures result > 0`) or stronger (`ensures result > 10`) postconditions returning `42`.
