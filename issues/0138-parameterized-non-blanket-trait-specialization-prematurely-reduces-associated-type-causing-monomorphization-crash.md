# Issue 0138: Parameterized Non-Blanket Trait Specialization (`Wrap<T>` vs `Wrap<u64>`) Prematurely Reduces `assoc Out` During `luna check`, Crashing Monomorphization (Second-Order Bypass of `0120` Defect C)

- **Severity**: **High (Generic Type-Checking Unsoundness & Post-Check Monomorphization Crash — Second-Order Bypass of `0120` Defect C)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` on `sound/fixes@f43fa7a2` (`luna-s1-w6`, `--sysroot library-s1-w6`)
- **Affected Subsystem**:
  - `compiler/fcu_tyres/src/associated.rs` (`is_impl_overridable_for_subject` / `project_associated_inner`)
  - `compiler/fcu_elab/src/sigs.rs` (`normalize_associated_type_term`)

## Authoritative `docs/` Citations
- `docs/traits/index.md` & `docs/traits/associated-types.md` (and `tmp/flurry-design-review/DR-0013-negative-trait-bound-proof-rules-and-specialization-assoc-finality.md`): A generic function `fn bad(w: Wrap<T>) where T` MUST type-check soundly for ALL valid instantiations of `T` (parametricity / definition-site soundness). When a trait impl `impl OutTy for Wrap<T> where T` can be specialized by a more specific impl `impl OutTy for Wrap<u64>` with a different `assoc Out`, `Wrap<T>.as(OutTy).Out` MUST remain an unreduced rigid associated-type projection during generic checking rather than prematurely collapsing to `i32`!

## Summary
Wave 6 fixed `0120` Defect C for **blanket** impls (`impl Id for T where T` overridden by `impl Id for u64`). However, the same bug persists for **parameterized non-blanket** impls (`impl OutTy for Wrap<T> where T` overridden by `impl OutTy for Wrap<u64>`):

1. `luna check` prematurely reduces `Wrap<T>.as(OutTy).Out` to `i32` inside `fn bad(w: Wrap<T>) -> i32 where T`, **falsely accepting** `let v: i32 = ww.as(OutTy).make();` with **exit code 0**!
2. When `luna build` monomorphizes `bad<u64>(Wrap<u64> { x: 0u64 })`, `Wrap<u64>.as(OutTy).Out` resolves to `u64`, crashing codegen with a post-check specialization error (`type mismatch: expected i32, found u64`)!

## Minimal Self-Contained Repro (`so120b_three_level_assoc_type.fl`)
```flurry
struct Wrap where T { x: T }

trait OutTy {
    assoc Out: Type;
    fn make(*self) -> Self.Out;
}

impl OutTy for Wrap<T> where T {
    assoc Out: Type = i32;
    fn make(*self) -> i32 = 10;
}

impl OutTy for Wrap<u64> {
    assoc Out: Type = u64;
    fn make(*self) -> u64 = 42u64;
}

fn bad(w: Wrap<T>) -> i32 where T {
    var ww = w;
    -- MUST FAIL `luna check` with E2202: `Wrap<T>.as(OutTy).Out` is overridable by `Wrap<u64>`!
    let v: i32 = ww.as(OutTy).make();
    v
}

fn main() -> i32 {
    bad<u64>(Wrap<u64> { x: 0u64 })
}
```

## Exact Expected vs Actual Output
Commands run against `tmp/formals/deep-audit/luna-current` (`luna-s1-w6`, `sound/fixes@f43fa7a2`) with `--sysroot tmp/formals/deep-audit/library-s1-w6 --cache-dir tmp/formals/deep-audit/cache-s1-w6`:
- **Expected**: `luna check` rejects `bad` with `[E2202] type mismatch: expected i32, found Wrap<T>.as(OutTy).Out` (matching `0120` Defect C's behavior for blanket `for T`).
- **Actual**:
  - `luna check`: **exit 0** (FALSE ACCEPT!)
  - `luna build --opt-level 0` and `--opt-level 2`: **exit 1 (post-check specialization crash)**:
    ```text
    luna: error: failed to specialize `so120b_three_level_assoc_type.bad` with 1 type arg(s): Failed(DiagId(0)) (type mismatch: expected `i32`, found `u64` @ SourceSpan { start: 342, end: 374 })
    ```

## Formal Verification (Z3)
Modeled in `tmp/formals/deep-audit/round-84a05d05/w29/verify_w29_soundness.py`:
- `0138 Wrap<T> assoc Out prematurely reduced while Wrap<u64> overrides it`: **SAT** (`T = u64`, `check_reduced_out = i32 != mono_actual_out = u64`).

## Root Cause & Recommended Fix
In `compiler/fcu_tyres/src/associated.rs` (`is_impl_overridable_for_subject`):
- Currently, `is_impl_overridable_for_subject` only considers an impl overridable when the impl's target head is a bare type parameter (blanket `impl Trait for T`), missing parameterized targets like `Wrap<T>` whose subject still contains symbolic `Bound`/`Rigid` type parameters!
- Whenever the queried `subject` contains ANY symbolic/rigid type parameter (not only at the top-level head, e.g., `Wrap<T>`, `Tuple<T, U>`, `?T`), check whether the matched impl is **overridable** (either there exists a strictly more specific impl in the trait's impl set whose head unifies with `subject` — OR, per open-world specialization finality in `DR-0013`, any impl whose `assoc` item is not marked `final` and whose subject contains symbolic type arguments must not reduce its associated type eagerly!).
- Note: Concrete non-symbolic subjects (like `NodeHandle`, `Wrap<i32>`, `Wrap<u64>`) contain zero symbolic type arguments and continue reducing immediately without regressing `0094` or `VariantPatternView`.
