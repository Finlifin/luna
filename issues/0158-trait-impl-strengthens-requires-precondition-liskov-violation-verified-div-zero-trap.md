# Issue 0158: Trait `impl` Can Strengthen `requires` Preconditions Beyond the Trait Declaration — Liskov Substitution Violation Lets `verified fn` Generic Callers Divide by Zero (`SIGILL`)

- **Severity**: **High** (Behavioral subtyping / Liskov substitution violation breaking `verified fn` soundness for generic `T :- Trait` callers)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` (reproduced on `sound/fixes@32e18f04` / `luna-s1-w8`, `--sysroot library-s1-w8`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/sigs.rs` / `compiler/fcu_verify/src/flow_behavior.rs` (trait `impl` conformance checking validates parameter/return types, but never checks that an `impl` method does not introduce stricter `requires` preconditions than the trait method declaration!)

---

## Authoritative Semantics

- **`docs/verification/index.md` & `docs/traits/index.md`**:
  - Behavioral subtyping (Liskov Substitution Principle) requires that an `impl Trait for T` method's precondition be **no stronger** than the trait declaration's precondition (`trait_requires => impl_requires`), and its postcondition be **no weaker** (`impl_ensures => trait_ensures`).
  - Generic `verified fn` callers bounded by `T :- Trait` can only verify against `Trait`'s declared `requires` contract. If an `impl` silently adds an extra `requires d > 0` not present on `Trait`, then the `impl` body relies on `d > 0` to prove `100 / d` safe while generic `verified fn` callers legally pass `d = 0`, producing a verified function that traps with `SIGILL`!

---

## Minimal Self-Contained Repro

Saved at `tmp/formals/deep-audit/round-84a05d05/w36/w1_impl_strengthens_requires_generic.fl`:

```flurry
trait DivOp {
    verified fn div_it(*self, d: i32) -> i32;
}

struct Impl {}
impl DivOp for Impl {
    -- Strengthens `requires` beyond `trait DivOp` (which has NO `requires`)!
    verified fn div_it(*self, d: i32) -> i32 where requires d > 0 {
        100 / d
    }
}

verified fn call_gen(op: *T, d: i32) -> i32 where T :- DivOp {
    op.as(DivOp).div_it(d)
}

verified fn main() -> i32 {
    var imp = Impl {};
    call_gen<Impl>(imp.ref, 0)
}
```

---

## Expected vs Actual Output

### Expected
- `impl DivOp for Impl` MUST be rejected at compile time (e.g., `E7504` / impl contract conformance error: `impl` method `div_it` cannot strengthen `requires` precondition beyond trait declaration `DivOp.div_it`).

### Actual (on `luna-s1-w8` / `sound/fixes@32e18f04`)
```text
$ luna check w1_impl_strengthens_requires_generic.fl --sysroot library-s1-w8
(exit code 0, ZERO diagnostics!)

$ luna build --opt-level 0 / 2 ... && ./w1.bin
Illegal instruction (core dumped)
RUN: O0=132 (SIGILL) | O2=132 (SIGILL)
```

Every function in the program (`div_it`, `call_gen`, `main`) is marked `verified fn`, passes `luna check` with zero errors, and immediately traps with `SIGILL` (`100 / 0`) at runtime at both `-O0` and `-O2`!

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w36/verify_w36_soundness.py`:
- **SAT (unsound)**: `d = 0`, `trait_requires = True`, `impl_requires = (d > 0) = False`, `impl_accepted = True` => generic `verified fn` satisfies `trait_requires` yet violates `impl_requires`.
- **UNSAT (soundness restored)**: enforcing `impl_accepted => (trait_requires => impl_requires)` makes the violation unsatisfiable.

---

## Root Cause Analysis

1. When checking `impl Trait for T`, `fcu_elab` checks method signatures (parameter types, return type, purity/unsafe), but **never compares the `impl` method's `contracts.preconditions` (`requires`) against the trait method's `contracts.preconditions`**.
2. During `fcu_verify/src/flow_behavior.rs`:
   - Verifying `Impl.div_it` assumes `Impl.div_it`'s own `requires d > 0`, so `100 / d` is proven division-by-zero-free!
   - Verifying generic `call_gen<T :- DivOp>` checks `DivOp.div_it`'s `requires` (which is empty!), so `op.as(DivOp).div_it(d)` passes with arbitrary `d = 0`!
   - Even monomorphizing `call_gen<Impl>` does not re-reject `call_gen` or `Impl.div_it`, so the entire `verified fn` program compiles cleanly and crashes with `SIGILL`.

---

## Recommended Fix

1. **Enforce behavioral subtyping (`trait_requires => impl_requires` and `impl_ensures => trait_ensures`) on trait `impl` methods in `compiler/fcu_verify/src/flow_behavior.rs` (or `fcu_elab/src/sigs.rs`)**:
   - When verifying a method belonging to an `impl Trait for T` (where `meta.implements_trait_member` / corresponding trait member `trait_decl` exists):
     - Every runtime `requires` predicate on the `impl` method MUST be provably implied by the trait method's `requires` predicates (starting from an `ArithEnv` refined by `trait_decl`'s `requires` clauses; if any `impl` `requires` predicate cannot be proven `Some(true)` from `trait_decl`'s `requires`, emit `E7504`!).
     - Conversely, verify that the `impl` method satisfies every `ensures` postcondition declared on `trait_decl` (so an `impl` cannot weaken `ensures` either).
2. **Regression tests**:
   - Negative `E7504` test for `w1_impl_strengthens_requires_generic.fl` (impl adds `requires d > 0` when trait has none) and `impl` tightening `requires d > 10` when trait has `requires d > 0`.
   - Positive test allowing an `impl` to repeat the exact same `requires d > 0` or weaken it (e.g., trait has `requires d > 10`, impl has `requires d > 0` or no `requires`).
