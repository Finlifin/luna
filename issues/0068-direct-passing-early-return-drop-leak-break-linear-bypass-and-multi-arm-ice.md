# Issue 0068: `^attrs.effects.direct_passing` Second-Order Resource Bypass — Loop `break`/`continue` Bypasses `Linear`, Early Return Leaks `Drop`, and Multi-Arm Diverging Handler Triggers LLVM Verifier ICE

- **Severity**: Critical (Resource Soundness — `Linear` Obligation Bypass via `break`/`continue`, `Drop` Resource Leak on Early Exit, and LLVM Verifier ICE)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (`dev@84a05d05`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/affine_cleanup.rs` (`ExprView::Break` / `ExprView::Continue` missing `active_linear_dp_ops` check; `ExprView::EffectHandle` L2368-2474)
  - `compiler/fcu_iir/src/lower.rs` & `compiler/fcu_iir/src/llvm_emit.rs` (cleanup of eagerly-evaluated `DirectPassing` slots on early return/break/error propagation and diverging multi-arm handlers)
- **Authoritative `docs/` Citations**:
  - [`docs/algebraic-effect-and-delimited-continuation/direct-passing.md`](../docs/algebraic-effect-and-delimited-continuation/direct-passing.md) (`direct_passing` handler values are evaluated once at handler installation and follow standard affine/linear/drop ownership rules)
  - [`docs/resource-management/linearity.md`](../docs/resource-management/linearity.md) & [`docs/resource-management/drop-elaboration.md`](../docs/resource-management/drop-elaboration.md) (`Linear` resources MUST be consumed along every control-flow exit; unconsumed `Drop` values MUST run their destructor on every exit path)
  - Second-order bypass of [`issues/0034-direct-passing-resource-double-free-and-leak.md`](0034-direct-passing-resource-double-free-and-leak.md)

---

## Summary

Issue 0034 fixed normal exit and `return`/error-propagation checks for `^attrs.effects.direct_passing` resource slots, but left **three second-order soundness/codegen holes**:

1. **Defect A — `Linear` `direct_passing` obligation completely bypassed via `break` / `continue` (`affine_cleanup.rs`)**:
   - `affine_cleanup.rs` checks `self.active_linear_dp_ops` on `ExprView::Return` (L4265) and early error/optional propagation (L4409), **but NOT on `ExprView::Break` or `ExprView::Continue`** that jump out of an enclosing `EffectHandle`!
   - Result: Installing a `Linear` `direct_passing` effect inside a loop and executing `break` (or `continue`) inside `do { if cond { break; } let m = eff_a()#; m.close() }# { eff_a() => MustClose { ... } }` passes `luna check` with 0 diagnostics and silently abandons the `Linear` resource!

2. **Defect B — `Drop` `direct_passing` slot completely leaked on early `return` / `break` / error exit out of `do { ... }#` (`fcu_iir/src/lower.rs` & `llvm_emit.rs`)**:
   - When a `Drop` `direct_passing` value (`eff_a() => Tracked { ... }`) is eagerly installed and the handled `do { if bail { return 42i32; } let t = eff_a()#; t.id }#` block takes the early `return` without consuming `eff_a`, `fcu_iir` only emits the conditional drop of the `direct_passing` slot on normal fallthrough out of `EffectHandle` — **never on early exit paths**!
   - Result: `Tracked.drop()` NEVER runs (`ctr.drops == 0` at both `-O0` and `-O2`)!

3. **Defect C — Multi-arm `direct_passing` handler with diverging second arm triggers LLVM module verification ICE (`llvm_emit.rs`)**:
   - In `do { ... }# { eff_a() => Tracked { ... }, eff_b() => return 42i32 }`, `eff_a` evaluates and constructs `Tracked`, then `eff_b` returns early (`42i32`).
   - Result: `luna check` exits `0`, then `luna build` crashes at both `-O0` and `-O2` with `LLVM module verification failed (pre-opt): Basic Block in function '...' does not have terminator!` (and must also drop `eff_a`'s already-constructed `Tracked` before returning).

---

## Formal Counterexample (Z3 4.16.0)

Script: [`tmp/formals/deep-audit/round-84a05d05/verify_w3_soundness.py`](../tmp/formals/deep-audit/round-84a05d05/verify_w3_soundness.py)

```text
[Issue 0068: DirectPassing Linear bypass via break counterexample] sat [dp_installed = True,
 consumed = False,
 break_checks_dp_linear = False,
 exited_via_break = True]
```

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: `Linear` `direct_passing` Bypass via Loop `break`

File: [`tmp/formals/deep-audit/round-84a05d05/w3_dp2/dp_break_linear_bypass.fl`](../tmp/formals/deep-audit/round-84a05d05/w3_dp2/dp_break_linear_bypass.fl)

```flurry
struct MustClose { id: i32 }
impl Linear for MustClose {}
impl MustClose {
    fn close(self) -> i32 {
        let MustClose { id } = self;
        id
    }
}

^attrs.effects.direct_passing
effect eff_a() -> MustClose;

pub fn main() -> i32 {
    var i: i32 = 0i32;
    while i < 1i32 {
        let _ = do {
            if i == 0i32 {
                break;
            }
            let m = eff_a()#;
            m.close()
        }# {
            eff_a() => MustClose { id: 7i32 },
        };
        i = i + 1i32;
    }
    42i32
}
```

- **Expected**: Rejected with `E7409` (`Linear` `direct_passing` effect `eff_a` must be consumed before `break` exits its handler scope).
- **Actual (`dev@84a05d05`)**: `luna check` **exit `0`**; `luna build` **exit `0`**; native run **exits `42`** with `MustClose` silently abandoned!

### Repro 2: `Drop` `direct_passing` Leak on Early Return

File: [`tmp/formals/deep-audit/round-84a05d05/w3_dp2/dp_early_ret_drop_leak.fl`](../tmp/formals/deep-audit/round-84a05d05/w3_dp2/dp_early_ret_drop_leak.fl)

```flurry
struct Counter { drops: i32 }
struct Tracked { c: *Counter, id: i32 }
impl Drop for Tracked {
    fn drop(*self) -> () {
        self.c.*.drops.* = self.c.*.drops.* + 1i32;
    }
}

^attrs.effects.direct_passing
effect eff_a() -> Tracked;

fn test_early_ret(c: *Counter, bail: bool) -> i32 {
    do {
        if bail {
            return 42i32;
        }
        let t = eff_a()#;
        t.id
    }# {
        eff_a() => Tracked { c: c, id: 1i32 },
    }
}

pub fn main() -> i32 {
    var ctr = Counter { drops: 0i32 };
    let _ = test_early_ret(ctr.ref, true);
    ctr.drops
}
```

- **Expected**: `ctr.drops == 1` (exit code `1`).
- **Actual (`dev@84a05d05`)**: Exit code **`0`** at BOTH `-O0` and `-O2` (`Tracked.drop()` never ran!).

### Repro 3: Multi-Arm Diverging `direct_passing` Handler LLVM Verifier ICE

File: [`tmp/formals/deep-audit/round-84a05d05/w3_dp2/dp_two_arm_early_return_drop_leak.fl`](../tmp/formals/deep-audit/round-84a05d05/w3_dp2/dp_two_arm_early_return_drop_leak.fl)

- **Expected**: Clean compile & `ctr.drops == 1` (dropping `eff_a`'s already-evaluated `Tracked` before `eff_b` returns `42i32`).
- **Actual (`dev@84a05d05`)**: `luna check` **exit `0`**; `luna build` fails at both `-O0` and `-O2` with `LLVM module verification failed (pre-opt): Basic Block in function '...' does not have terminator!`.

---

## Root Cause Analysis & Recommended Fix

1. **`compiler/fcu_verify/src/affine_cleanup.rs`**:
   - Tag each entry in `active_linear_dp_ops` with the enclosing loop nesting depth / scope depth where the `EffectHandle` was entered.
   - On `ExprView::Break(label)` and `ExprView::Continue(label)`, check every `active_linear_dp_ops` entry whose handler scope is strictly inside the target loop; if its `dp_slot_state` is not `Moved`, emit `E7409` (`LINEAR_NOT_CONSUMED`).
2. **`compiler/fcu_iir/src/lower.rs` & `llvm_emit.rs`**:
   - Bind each non-`Copy` `DirectPassing` handler slot to a regular scoped drop-flag-tracked local inside the `EffectHandle` cleanup scope (initialized as soon as its handler arm finishes, cleared when consumed by `EffectRequest`), so `Return`, `Break`, `Continue`, error propagation, AND a later diverging `DirectPassing` handler arm ALL automatically run the standard scoped conditional drop glue AND never leave unterminated LLVM basic blocks!
