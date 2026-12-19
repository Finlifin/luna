# Issue 0245 · `requires` clause enforcement bypass: `NotTraitBound` ignored in `capabilities.rs:409`, relational/disjunctive `requires` (`>`, `<`, `or`) silently dropped in `sigs.rs`, and unreduced `ComptimePred` silently accepted in generic context

- **Severity**: **Sev-0** (Type-system soundness breach — second-order bypass of Issue `0123`: negated trait bounds on `impl` are completely unenforced, relational/disjunctive `requires` predicates on `fn` compile and execute with violated comptime arguments, and unproved `ComptimePred` trait impls pass `luna check` in unconstrained generics)
- **Status**: Resolved (`swarm/fix-elab`: implemented `ClauseItem::NotTraitBound` and strict PTC-proved `ClauseItem::ComptimePred` in `fcu_tyres::discharge_clauses` + `PtcOracle::{prove_not_trait_bound,prove_comptime_pred}` + `executor.rs` `ComptimePred` PTC seeding + negated `DEFERRED_PREDICATE` conjuncts)
- **Affected Subsystem**:
  - `compiler/fcu_tyres/src/capabilities.rs:409` (`discharge_clauses` ignores `ClauseItem::NotTraitBound { .. } => {}`)
  - `compiler/fcu_tyres/src/capabilities.rs:531-543` (`discharge_clauses` silently accepts `ClauseItem::ComptimePred` whenever normalization does not yield `ValBool`)
  - `compiler/fcu_elab/src/sigs.rs:1384-1539` (`extract_type_clauses` silently drops relational/disjunctive predicates `>`, `<`, `>=`, `<=`, `or`)

## Authoritative `docs/` Citations

- `docs/traits/declarations.md`, `docs/traits/implementation-resolution.md`, & `docs/comptime/normalization-and-instantiation.md`:
  - Every `requires` constraint on a `trait`, `impl`, or `fn` is a mandatory type-level precondition: an `impl` with `requires not(T :- Forbidden)` MUST NOT be selected when `T :- Forbidden` holds (nor without a proof in generic contexts).
  - Relational and boolean `requires` constraints on comptime parameters (e.g., `requires N > 0`, `requires N < 5`, `requires N == 1 or N == 2`) MUST be enforced at call/instantiation sites — silently discarding unrecognized `requires` clauses violates type soundness.
  - Under Flurry's definitional generic checking (`normalization-and-instantiation.md`), a generic caller MUST prove every callee `requires` / trait-impl `ComptimePred` clause before instantiation; failing to discharge a symbolic `ComptimePred` MUST be rejected during elaboration (`luna check`), not silently accepted and crashed later during monomorphization.

## Root Cause Analysis

Issue `0123` enforced `NotTraitBound` and `ComptimePred` in `fcu_elab/src/exprs.rs:22489-22750` for **direct function-call capability clauses**, but left three coupled bypasses across trait-impl discharge and clause extraction:

1. **Defect A — `ClauseItem::NotTraitBound` is a complete no-op in `capabilities.rs:409`**:
   ```rust
   for clause in clauses {
       match clause {
           ClauseItem::TraitArg(_) | ClauseItem::NotTraitBound { .. } => {}
   ```
   When resolving whether `BadType :- SafeOnly` holds via `impl SafeOnly for T where T, requires not(T :- Forbidden) {}`, `discharge_clauses` completely skips `NotTraitBound`. Thus `BadType` (which explicitly implements `Forbidden`) satisfies `SafeOnly` with zero diagnostics (`check_rc=0`, `O0=42 | O2=42`)!

2. **Defect B — Relational & disjunctive `requires` predicates silently dropped in `sigs.rs:1384-1539`**:
   `extract_type_clauses` only handles `TraitBound`, `Binary(Eq | Ne | And)`, `Unary(Not)`, and a fallback `_ =>` arm that only pushes `ClauseItem::ComptimePred` if `eval_type_expr` produces `TermData::ComptimeCall | TermData::Bound | TermData::ValBool` without `ANY_TYPE` markers (lines 1525–1535). Relational expressions (`N > 0`, `N < 5`, `N >= 1`, `N <= 8`) and disjunctive expressions (`N == 1 or N == 2`) are not handled by `eval_type_expr` into those variants, so `extract_type_clauses` **silently discards them without emitting any clause or error**! Calls with violated arguments (`require_gt<.N = 0>()`, `require_lt<.N = 100>()`, `require_or<.N = 7>()`) pass `luna check` and execute cleanly (`O0=107 | O2=107`).

3. **Defect C — `ClauseItem::ComptimePred` silently accepted when not reduced to `ValBool` in `capabilities.rs:531-543`**:
   ```rust
   ClauseItem::ComptimePred { expr, expected } => {
       let e = normalize(pt, raw_e);
       if let semantic_pool::TermData::ValBool(actual) = pt.fcu.pool.view(e) {
           if actual != *expected {
               return Err(CapabilityOutcome::Unsatisfied);
           }
       }
   }
   ```
   If `e` remains symbolic (e.g., `is_positive(N)` inside an unconstrained generic `fn generic_bypass() where N: usize`), `discharge_clauses` falls through and returns `Ok(witnesses)`! Thus `generic_bypass` passes `luna check` (`check_rc=0`) without proving `is_positive(N)`, and only fails later during monomorphization (`luna: error: failed to specialize ... trait bound not satisfied: Wrapper<0> does not implement PositiveOnly`).

## Minimal Self-Contained Repros

### Repro 1 — `impl` with `requires not(T :- Forbidden)` Silently Accepts `BadType :- Forbidden` (`O0=42 | O2=42`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w76_wave16/w76_11_impl_not_trait_bound_bypass.fl`:

```flurry
trait Forbidden {}
struct BadType { x: i32 }
impl Forbidden for BadType {}

trait SafeOnly {}

impl SafeOnly for T
where T,
requires not(T :- Forbidden)
{}

fn only_for_non_forbidden(x: *T) -> i32
where T,
requires T :- SafeOnly
{
    return 42;
}

fn main() -> i32 {
    let b = BadType { x: 1 };
    -- BadType implements Forbidden, so `BadType :- SafeOnly` MUST BE REJECTED!
    return only_for_non_forbidden(b.ref);
}
```

### Repro 2 — Relational & Disjunctive `requires` Silently Dropped (`O0=107 | O2=107`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w76_wave16/w76_11c_requires_gt_lt_live.fl`:

```flurry
fn require_gt() -> i32
where N: usize,
requires N > 0
{
    return N.as(i32);
}

fn require_lt() -> i32
where N: usize,
requires N < 5
{
    return N.as(i32);
}

fn require_or() -> i32
where N: usize,
requires N == 1 or N == 2
{
    return N.as(i32);
}

fn main() -> i32 {
    let a = require_gt<.N = 0>();
    let b = require_lt<.N = 100>();
    let c = require_or<.N = 7>();
    return a + b + c;
}
```

### Repro 3 — Unconstrained Generic Passes `luna check` (`check_rc=0`) on `ComptimePred`-Guarded `impl`, Fails Only at Monomorphization
Saved at `tmp/formals/deep-audit/round-84a05d05/w76_wave16/w76_11b_requires_cmp_and_pred_bypass.fl`:
```flurry
pure comptime fn is_positive(n: usize) -> bool { return n > 0; }
trait PositiveOnly {}
struct Wrapper where N: usize { x: i32 }
impl PositiveOnly for Wrapper<N> where N: usize, requires is_positive(N) {}
fn require_positive_wrapper() -> i32 where N: usize, requires Wrapper<N> :- PositiveOnly { return N.as(i32); }
fn generic_bypass() -> i32 where N: usize { return require_positive_wrapper<.N = N>(); }
```

## Exact Expected vs Actual Output

| Repro | Expected | Actual `check` | Actual `build` & Run |
|---|---|---:|---|
| `w76_11_impl_not_trait_bound_bypass.fl` | Reject `E2237`: `BadType` violates `not(T :- Forbidden)` | **`0` (false accept)** | **`O0=42 \| O2=42`** |
| `w76_11c_requires_gt_lt_live.fl` | Reject `E2237`: `0 > 0`, `100 < 5`, `7 == 1 or 7 == 2` are false | **`0` (false accept)** | **`O0=107 \| O2=107`** |
| `w76_11b_requires_cmp_and_pred_bypass.fl` | Reject `generic_bypass` during `luna check` (unproved `is_positive(N)`) | **`0` (false accept)** | `build` fails later in mono: `failed to specialize generic_bypass` |

## Formal Z3 Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w76_wave16/verify_w76_soundness.py`:
- Prong A: `impl_forbidden == True && impl_safe_only_buggy != impl_safe_only_sound` is **SAT**.
- Prong B: `N = 0` satisfies `N >= 0 && buggy_accept && !(N > 0)` (**SAT**).
- Prong C: Unconstrained `N_sym >= 0` does not entail `N_sym > 0` (**SAT** counterexample `N_sym = 0`).

## Recommended Fix

1. In `compiler/fcu_tyres/src/capabilities.rs:409`: discharge `ClauseItem::NotTraitBound` properly (check that `subject` does NOT satisfy `trait_id` via `discharge_trait_goal_inner`, and in open/rigid generic contexts require a negative proof in lexical `caps` / PTC or mutual exclusion, matching `fcu_elab/src/exprs.rs:22489-22599`).
2. In `compiler/fcu_tyres/src/capabilities.rs:531-543`: when `e` does NOT normalize to `ValBool(actual)`, do NOT fall through to `Ok`: require `e` to be entailed by lexical `caps` / PTC (or return `Err(CapabilityOutcome::Unsatisfied)`).
3. In `compiler/fcu_elab/src/sigs.rs:1384-1539`: lower relational and boolean `requires` expressions (`<`, `<=`, `>`, `>=`, `or`, arithmetic comparisons) into `ClauseItem::ComptimePred` (or dedicated symbolic/PTC predicates) and NEVER silently drop an unsupported `requires` clause — if a clause cannot be represented, emit a hard diagnostic rather than silently accepting it!
