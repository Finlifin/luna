# Issue 0223: `hoist_partial_eval_operands` Bypassed in `DynCall`, Calls with `comptime` Args, `EffectRequest`, and Closure Callees — 100%-Safe `Drop` Leaks & `Linear` Abandonment

- **Severity**: Sev-0 (Universal `Linear` obligation abandonment bypassing `E7409` AND silent `Drop` leaks / `MutexGuard` deadlocks across four core expression forms in 100%-safe Flurry)
- **Status**: Resolved (`swarm/fix-elab`: `hoist_partial_eval_operands` skips individual comptime-only operands instead of bailing out, hoists operands across `DynCall`, `EffectRequest`, and indirect/closure callees, and `body_expr_may_exit_early` traverses `DirectPassing` `EffectRequest`, `DynCast`, `Intrinsic`, `EffectComputation`, bit writes, and `Match`/`LetPattern` pattern expressions)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs`:
    - lines 32998–33050 (`hoist_partial_eval_operands`: bails out completely at lines 33030–33034 whenever ANY operand in `0..=last_exit` is comptime-only, e.g., `comptime T: Type` or `comptime N: usize`)
    - lines 13923–13927 & 17908–17913 (hoists only `arg_exprs` / `arg_expr_vec`, NEVER hoisting the `callee` expression when calling a closure capturing `Drop` or `Linear` values, and skipping `callee_is_abi_variadic`)
    - `ExprView::DynCall` elaboration site (never invokes `hoist_partial_eval_operands` on receiver + arguments)
    - `ExprView::EffectRequest` elaboration site (never invokes `hoist_partial_eval_operands` on arguments)
    - lines 32797–32961 (`body_expr_may_exit_early` also omits `ExprView::ErrorElim` / `ExprView::OptionalElim`)

## Authoritative Semantics (`docs/`)
- `docs/types/resources.md` & Issue `0026` (D26-B): Flurry evaluates operands left-to-right. Whenever an earlier operand produces a `Drop` or `Linear` value and a later operand may exit early (`!`, `return`, `break`, `continue`, or a suspending effect request):
  1. Every already-evaluated `Drop` temporary MUST be dropped on the early-exit path (preventing memory leaks and `MutexGuard` deadlocks).
  2. Every already-evaluated `Linear` temporary MUST trigger compile-time error `E7409` (`Linear` value must be consumed exactly once before early exit).

## Root Cause Analysis

`hoist_partial_eval_operands` (`compiler/fcu_elab/src/exprs.rs:33004-33050`) is the sole mechanism by which `fcu_elab` turns partially-evaluated temporary operands into tracked `let` locals inside a `CallPrep` block so `affine_cleanup` can drop them on early exit and enforce `E7409` on `Linear` values. Four independent gaps completely bypass this mechanism:

1. **Calls with any `comptime` parameter bail out completely (`exprs.rs:33030-33034`)**:
   ```rust
   if (0..=last_exit)
       .any(|k| is_comptime_only_term_elab(elab.pt.fcu, elab.body.expr_ty(elems[k]).core))
   {
       return stmts;
   }
   ```
   Whenever a runtime function takes a `comptime` parameter (such as `fn sink(comptime T: Type, a: Ticket, b: Ticket)`), `elems[0]` has type `Type` (`is_comptime_only_term_elab == true`), causing `hoist_partial_eval_operands` to return an empty `stmts` list and leave **all** runtime `Drop`/`Linear` arguments unhoisted!
2. **`ExprView::DynCall` never calls `hoist_partial_eval_operands`**: `d.take(Ticket { id: 1 }, if flag { return 42 } else { ... })` never hoists argument `0` (or by-value receiver).
3. **`ExprView::EffectRequest` never calls `hoist_partial_eval_operands`**: `emit_lin(Ticket { id: 1 }, if flag { return 42 } else { ... })#` never hoists argument `0`.
4. **Closure / indirect `callee` expression is never hoisted (`exprs.rs:13924, 17910`)**: `hoist_partial_eval_operands` is applied only to `&mut arg_exprs`, NOT to the `callee` expression itself, so `(|x| { let Ticket { id } = tk; id + x })(if flag { return 42 } else { 1 })` evaluates the move-capturing closure before the early-exiting argument and silently leaks `Drop` / abandons `Linear` captures!

## Formal Verification (Z3 SMT Proof)
Script: `tmp/formals/deep-audit/round-84a05d05/w70_wave10/verify_w70_soundness.py`
```text
[PASS] 0223 (DynCall): SAT witness — Linear abandoned (no E7409) & Drop leaked (drops=0)
[PASS] 0223 (Call_with_comptime_arg): SAT witness — Linear abandoned (no E7409) & Drop leaked (drops=0)
[PASS] 0223 (EffectRequest): SAT witness — Linear abandoned (no E7409) & Drop leaked (drops=0)
[PASS] 0223 (Closure_callee): SAT witness — Linear abandoned (no E7409) & Drop leaked (drops=0)
```

## Minimal Self-Contained Repros (100% Safe Flurry, ZERO `unsafe`)

### Repro 1: Normal `Call` with `comptime T: Type` Parameter (`w70_1g_comptime_arg_bypasses_hoist_drop_linear.fl`)
```flurry
struct Ticket { id: i32, }
impl Linear for Ticket {}

struct Tracker { id: i32, drops: *i32, }
impl Drop for Tracker { fn drop(*self) { self.*.drops.* = self.*.drops.* + 1; } }

struct FailErr { code: i32, }
^attrs.compilation.inline_never fn always_fail_t() -> !FailErr Tracker { error FailErr { code: 1 } }
^attrs.compilation.inline_never fn always_fail_lin() -> !FailErr Ticket { error FailErr { code: 1 } }

^attrs.compilation.inline_never fn sink_t(comptime T: Type, a: Tracker, b: Tracker) -> i32 { let _ = (a, b); 1 }
^attrs.compilation.inline_never fn sink_lin(comptime T: Type, a: Ticket, b: Ticket) -> i32 {
    let Ticket { id: x } = a; let Ticket { id: y } = b; x + y
}

^attrs.compilation.inline_never fn test_drop_leak(drops: *i32) -> !FailErr i32 {
    sink_t(i32, Tracker { id: 1, drops: drops }, always_fail_t()!)
}

^attrs.compilation.inline_never fn test_linear_abandon() -> !FailErr i32 {
    sink_lin(i32, Ticket { id: 1 }, always_fail_lin()!)
}

pub fn main() -> i32 {
    var drops: i32 = 0;
    let _ = test_drop_leak(drops.ref);
    let r = test_linear_abandon() match { v! => v, error _ => 42 };
    r + drops * 100
}
```

### Repro 2: `DynCall` (`w70_1e_dyn_call_linear_leak.fl` & `w70_1c_early_ret_break_subexpr_drops.fl`)
- `d.take(Ticket { id: 1 }, if flag { return 42 } else { Ticket { id: 2 } })` abandons `Linear` `Ticket` without `E7409` (`CHECK=0 | O0=42 | O2=42`) and leaks `Drop` `Tracker` (`w70_1c`: bit 64 set, `d7 == 0`).

### Repro 3: `EffectRequest` (`w70_1h_eff_req_bypasses_hoist_drop_linear.fl`)
- `emit_t(Tracker { ... }, if flag { return 10 } else { ... })#` leaks `Tracker` (`drops == 0`), and `emit_lin(Ticket { id: 1 }, if flag { return 42 } else { ... })#` abandons `Linear` `Ticket` without `E7409` (`CHECK=0 | O0=42 | O2=42`).

### Repro 4: Move-Capturing Closure Callee (`w70_1i_closure_callee_early_exit_drop_linear.fl`)
- `(|x: i32| { let _ = t; x })(if flag { return 10 } else { 1 })` leaks `Tracker` (`drops == 0`), and `(|x: i32| { let Ticket { id } = tk; id + x })(if flag { return 42 } else { 1 })` abandons `Linear` `Ticket` without `E7409` (`CHECK=0 | O0=42 | O2=42`).

## Exact Observed vs Expected Output
Commands run against `tmp/formals/deep-audit/luna-s1-wave18 --sysroot tmp/formals/deep-audit/library-s1-wave18`:
- **Expected**: All four `Linear` cases fail `luna check` with `E7409`, and all four `Drop` cases invoke `Tracker.drop` exactly once (`drops == 1`).
- **Actual**:
  - `w70_1g` (comptime arg `Call`): **`CHECK=0 | O0=42 | O2=42`** (`drops == 0`, `Linear` abandoned!)
  - `w70_1e` (`DynCall` `Linear`): **`CHECK=0 | O0=42 | O2=42`** (`Linear` abandoned!) + `w70_1c` (`DynCall` `Drop`): **`O0=64 | O2=64`** (`d7 == 0`, `Drop` leaked!)
  - `w70_1h` (`EffectRequest`): **`CHECK=0 | O0=42 | O2=42`** (`drops == 0`, `Linear` abandoned!)
  - `w70_1i` (closure `callee`): **`CHECK=0 | O0=42 | O2=42`** (`drops == 0`, `Linear` abandoned!)

## Recommended Fix
1. In `hoist_partial_eval_operands` (`compiler/fcu_elab/src/exprs.rs:33030-33034`): instead of bailing out when ANY operand is comptime-only, simply **skip** hoisting individual comptime-only operands (`if is_comptime_only_term_elab(...) { continue; }`) while hoisting all runtime operands in `0..=last_exit`!
2. Invoke `hoist_partial_eval_operands` for **all** multi-operand runtime expression forms:
   - `ExprView::DynCall` (receiver + arguments)
   - `ExprView::EffectRequest` (arguments)
   - `ExprView::Call` / `CallSimple` / `CallIndirect` (include `callee` as element `0` when `callee` is a non-trivial runtime expression such as a closure or `Drop`/`Linear`-producing expression, and hoist runtime args even for variadic calls!)
   - `ExprView::DynCast` (`value` + `env_args`)
3. Add `ExprView::ErrorElim` and `ExprView::OptionalElim` traversal to `body_expr_may_exit_early` (`exprs.rs:32797-32961`).
