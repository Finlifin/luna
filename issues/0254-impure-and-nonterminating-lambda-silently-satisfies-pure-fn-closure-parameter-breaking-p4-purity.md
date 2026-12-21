# Issue 0254 · Closure unification strips `TermData::PureFunction` without checking purity, allowing impure and non-terminating lambdas to satisfy `pure fn` / `%c pure fn` parameters and execute inside `pure fn` (`O0=42 | O2=42`)

- **Severity**: **Sev-1** (P4 runtime purity & termination contract breach — arbitrary impure lambdas mutating global atomics, performing `system()` I/O, or looping forever silently satisfy `pure fn(...)` and `%c pure fn(...)` parameters and execute inside `pure fn`)
- **Status**: Resolved (`swarm/fix-elab`: promoted closures with provably P4-pure bodies to `TermData::PureFunction` in `elaborate_closure_expr` and enforced `exp_is_pure => fnd_is_pure` on both plain `pure fn` and `%c pure fn` closure unification in `unify_expected_inner`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:27604-27640` (`TermData::Closure` vs `TermData::PureFunction` strips `PureFunction` without checking `exp_is_pure => fnd_is_pure`)
  - `compiler/fcu_elab/src/exprs.rs:27655-27729` (`TermData::Closure` vs `TermData::ContextualClosure { signature: PureFunction(..) }` strips `PureFunction` without checking `exp_is_pure => fnd_is_pure`)
  - `compiler/fcu_verify/src/flow_behavior.rs` (does not verify P4 purity on closures coerced to `pure fn` / `%c pure fn`)

## Authoritative `docs/` Citations

- `docs/resource-management/runtime-purity.md`: A `pure fn` (P4) prohibits `system()` I/O, global mutable/atomic state writes, external pointer mutation, and calling non-pure functions. Passing an impure named `fn` where `pure fn(...)` is expected is properly rejected (`E2202`, verified in `w78_13b`), and calling a non-pure `fn` pointer inside `pure fn` is properly rejected (`E7501`, verified in `w78_13`). A lambda/closure passed where `pure fn(...)` or `%c pure fn(...)` is expected MUST satisfy the exact same P4 purity contract.

## Root Cause Analysis

In `compiler/fcu_elab/src/exprs.rs:27611-27622` (non-capturing lambda -> plain `pure fn(...)`) AND `compiler/fcu_elab/src/exprs.rs:27710-27720` (lambda -> `%c pure fn(...)`):

```rust
let fnd_is_unsafe = matches!(elab.pool().view(fnd_sig), TermData::UnsafeFunction(_));
let exp_is_unsafe = matches!(elab.pool().view(exp_sig), TermData::UnsafeFunction(_));
if !fnd_is_unsafe || exp_is_unsafe {
    let exp_inner = match elab.pool().view(exp_sig) {
        TermData::PureFunction(inner) | TermData::UnsafeFunction(inner) => inner,
        _ => exp_sig,
    };
    let fnd_inner = match elab.pool().view(fnd_sig) {
        TermData::PureFunction(inner) | TermData::UnsafeFunction(inner) => inner,
        _ => fnd_sig,
    };
    return unify_expected_inner(...);
}
```

Both arms carefully enforce `fnd_is_unsafe => exp_is_unsafe`, **but completely omit the dual purity check `exp_is_pure => fnd_is_pure`**, blindly stripping `TermData::PureFunction` from `expected` before unifying signatures!
Because an ordinary lambda `|x: u64| -> u64 { ... }` has a non-pure signature and is never checked against P4 purity (`E7501`), passing ANY impure lambda (mutating global `AtomicU64`, performing I/O, or executing an infinite loop) to `pure fn call_pure_closure(f: %c pure fn(u64) -> u64, x: u64)` passes `luna check` (`check_rc=0`), compiles cleanly, and executes arbitrary impure mutations inside a `pure fn`!

## Minimal Self-Contained Repros

### Repro 1 — Impure Lambda Mutating Global `AtomicU64` Inside `pure fn` (`O0=42 | O2=42`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w78_wave18/w78_14d_impure_lambda_as_pure_fn.fl`:

```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static COUNTER: AtomicU64 = static_atomic_u64(0u64);

^attrs.compilation.inline_never
pure fn call_pure_closure(f: %c pure fn(u64) -> u64, x: u64) -> u64
where c: Type.vars.Closure
{
    let r1 = f(x);
    let r2 = f(x);
    return r1 + r2;
}

fn main() -> i32 {
    COUNTER.store(0u64, AtomicOrdering.relaxed);
    let _ = call_pure_closure(|x: u64| -> u64 {
        let cur = COUNTER.load(AtomicOrdering.relaxed);
        COUNTER.store(cur + x, AtomicOrdering.relaxed);
        x + 1u64
    }, 21u64);
    return COUNTER.load(AtomicOrdering.relaxed).as(i32);
}
```

### Repro 2 — Non-Terminating Infinite-Loop Lambda Passed as `%c pure fn` (`O0=124 | O2=124`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w78_wave18/w78_14e_nonterm_lambda_as_pure_fn.fl`:
- `call_pure_closure(|x: u64| -> u64 { var i = x; while i > 0u64 {} x }, 1u64)` passes `luna check` (`check_rc=0`) and hangs indefinitely inside a `pure fn`!

## Exact Expected vs Actual Output

| Repro | Expected | Actual `check` | Actual `-O0` | Actual `-O2` |
|---|---|---:|---:|---:|
| `w78_14d_impure_lambda_as_pure_fn.fl` | Reject `E7501`/`E2202`: impure lambda cannot satisfy `pure fn` | **`0` (false accept)** | **`42` (global mutated in `pure fn`!)** | **`42`** |
| `w78_14e_nonterm_lambda_as_pure_fn.fl` | Reject `E7501`/purity check | **`0` (false accept)** | **`124` (hangs in `pure fn`!)** | **`124`** |

## Formal Z3 Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w78_wave18/verify_w78_soundness.py`:
- `expected_pure_fn == True && lambda_is_pure == False` violates `expected_pure_fn => lambda_is_pure` (**SAT**).

## Recommended Fix

1. In `compiler/fcu_elab/src/exprs.rs:27611-27622` and `27710-27720`: check `exp_is_pure = matches!(view(exp_sig), TermData::PureFunction(_))`. When `exp_is_pure` is true, require that the closure is either explicitly typed `pure` or tagged with a required-pure flag so `flow_behavior.rs` MUST enforce full P4 purity (`E7501`) on the closure's body (rejecting global atomic writes, `system()` I/O, external pointer mutations, impure `Drop`, and impure calls).
2. Add regression tests asserting that both `w78_14d` (plain `pure fn(...)` and `%c pure fn(...)`) and `w78_14e` are rejected during `luna check`.
