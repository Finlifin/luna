# Issue 0058: `fcu_verify` Arith/Termination Prover Soundness Bypasses (Prefix `continue`, Discarded `and`/`or` & Effect-Handler Env, Signed `INT_MIN / -1` `P5` Trap Elision)

- **Severity**: Critical (Soundness / Verified-Mode False Accept / Silent `asserts` Elision / O0-vs-O2 Miscompilation via LLVM `willreturn` & `memory(none)`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (`dev@84a05d05`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/flow_behavior.rs` (`inspect_loop_header` L741-822, `verify_loop` L1398-1471, `ExprView::IntBinary` L1876-1925, `ExprView::And` / `ExprView::Or` L2301-2333, `ExprView::EffectHandle` L2397-2418)
  - `compiler/fcu_verify/src/arith_prover.rs` (`eval_expr_arith`, `eval_bool_predicate`)
- **Authoritative `docs/` Citations**:
  - [`docs/program-verification/safety.md`](../docs/program-verification/safety.md) (`verified fn` static proof obligation: all assertions, division safety, and termination clauses must hold on every reachable execution path)
  - [`docs/resource-management/runtime-purity.md`](../docs/resource-management/runtime-purity.md) (`P5` total purity requires guaranteed termination AND absence of traps/panics on all inputs)
  - [`docs/compilation/fcu-architecture/04-downstream-no-package.md`](../docs/compilation/fcu-architecture/04-downstream-no-package.md) §2.2–2.3 (`VerifyFlags::TERMINATES`, `VerifyFlags::NO_TRAP_OR_UNWIND`, `flow_elisions` check-elision soundness)

---

## Summary

Four independent soundness defects in Wave 2F's `arith_prover` / `flow_behavior` (`84a05d05`) allow **divergent loops**, **violated `asserts`**, and **trapping integer divisions/remainders** to pass `verified fn` + `^attrs.purity.p5`, silently eliding runtime `asserts` checks even at `-O0` and emitting unsound LLVM `willreturn nounwind memory(none)` attributes on callers that cause `-O2` to delete infinite loops and trapping calls:

1. **Bug A — Loop `decreases` termination bypass via prefix conditional `continue` (`flow_behavior.rs:778-814, 1448-1464`) and non-noop `leading_guard` (`flow_behavior.rs:766-771`)**:
   - `inspect_loop_header` only stops scanning for `decreases` on a top-level `ExprView::Continue(id)`, completely missing `continue` nested inside `if` / `match` / blocks before `decreases`. Then `verify_loop` (L1448-1453) probes ONLY `rest_stmts = &header.stmts[(dec_stmt_idx + 1)..]`, silently discarding every back-edge taken before `dec_stmt_idx`!
   - Separately, L766-771 sets `leading_guard = Some((condition, true))` and `start_idx = 1` when `else_branch` is an unconditional `break` **without** verifying `expr_is_noop(body, then_branch)`, so any mutation or `continue` inside `then_branch` is skipped by `rest_stmts`.
   - Result: An infinite loop is certified `VerifyFlags::TERMINATES` and `PurityTier::P5`; callers receive LLVM `willreturn memory(none)` and `-O2` deletes the infinite loop completely.

2. **Bug B — Discarded RHS `ArithEnv` in short-circuit `and`/`or` (`flow_behavior.rs:2301-2333`)**:
   - Both `ExprView::And(left, right)` and `ExprView::Or(left, right)` clone `r_env = env.clone()`, walk `right` on `&mut r_env`, and **drop `r_env` without joining it back into `env`**!
   - Any mutation inside `right` (e.g. `true and do { x = 0i32; true }`) is completely invisible to `flow_behavior` afterwards:
     - `asserts x == 1i32` is falsely proven `Some(true)` and **silently elided at `-O0` and `-O2`**;
     - `10i32 / x` passes `verified fn` + `^attrs.purity.p5` (`NO_TRAP_OR_UNWIND`), **traps with SIGILL (`-4`) at `-O0`**, and is **deleted/miscompiled (`rc=42` / garbage `rc=232`) at `-O2`**;
     - `while i > 0 { decreases i; let _ = true and do { i = i + 1; true }; i = i - 1; }` certifies an infinite loop as `TERMINATES` + `P5` (**hangs at `-O0`**, **returns `42` at `-O2`**).

3. **Bug C — Discarded handler-arm mutations in `EffectHandle` (`flow_behavior.rs:2397-2418`)**:
   - `ExprView::EffectHandle` walks each handler arm on a cloned `arm_env` and drops `arm_env` without joining into `env`, and `EffectRequest` (`L2382-2395`) only calls `havoc_address_taken(env)` (which does not havoc non-address-taken locals directly mutated by `AssignLocal` inside handler arms).
   - Result: Locals mutated by a handler arm (both normal and `^attrs.effects.direct_passing`) retain stale pre-effect values in `ArithEnv` both inside the handled block after `op()#` AND after the `do { ... }# { ... }` expression, silently eliding false `asserts` and falsely proving `10 / x` non-zero in `verified fn` (traps with SIGILL at runtime).

4. **Bug D — Signed `INT_MIN / -1` and `INT_MIN % -1` falsely certified `NO_TRAP_OR_UNWIND` + `P5` (`flow_behavior.rs:1880-1914`)**:
   - For `IntegerOp::DivideTrunc` and `IntegerOp::RemainderTrunc`, `flow_behavior` only checks `rv.is_nonzero || rv.interval.is_proven_nonzero()` (`-1 != 0`) and never checks whether signed `left` can be `T::MIN` while `right` can be `-1`.
   - Meanwhile `compiler/fcu_iir/src/llvm_emit.rs:6450-6475` faithfully emits a runtime `llvm.trap` on `left == T::MIN && right == -1`.
   - Because `flow_behavior` leaves `clears_no_trap = false`, `div_neg1(x: i64) -> i64 { x / -1i64 }` passes `verified fn` + `^attrs.purity.p5` (`VerifyFlags::NO_TRAP_OR_UNWIND`). Callers of `div_neg1(i64.MIN)` receive `willreturn nounwind memory(none)`, causing `-O0` to trap (`SIGILL`) while `-O2` deletes the call and returns `42`.

---

## Formal Counterexamples (Z3 4.16.0)

Script: [`tmp/formals/deep-audit/round-84a05d05/verify_w1_arith_soundness.py`](../tmp/formals/deep-audit/round-84a05d05/verify_w1_arith_soundness.py)

```text
$ python3 tmp/formals/deep-audit/round-84a05d05/verify_w1_arith_soundness.py
[1. Prefix-continue back-edge termination counterexample] sat [i = 5, i_next = 5]
[2. Short-circuit `and`/`or` discarded RHS env counterexample] sat [x_post = 0, x_pre = 1]
[3. Signed div/rem NO_TRAP_OR_UNWIND vs LLVM trap counterexample] sat [x = 9223372036854775808, y = 18446744073709551615]
ALL 3 FORMAL COUNTEREXAMPLES VERIFIED (SAT).
```

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: Prefix `if ... { continue; }` Infinite Loop Certified `P5` / `verified fn` (`willreturn` O0 vs O2 Miscompilation)

File: [`tmp/formals/deep-audit/round-84a05d05/arith/prefix_continue_infinite_loop.fl`](../tmp/formals/deep-audit/round-84a05d05/arith/prefix_continue_infinite_loop.fl)

```flurry
^attrs.purity.p5
pub verified fn inf_prefix_continue(n: i32) -> i32 {
    var i: i32 = n;
    while i > 0i32 {
        if i == 5i32 {
            continue;
        }
        decreases i;
        i = i - 1i32;
    }
    i
}

pub fn call_inf() -> i32 {
    let _ = inf_prefix_continue(5i32);
    42i32
}

pub fn main() -> i32 {
    call_inf()
}
```

- **Expected**: `luna check` MUST reject `inf_prefix_continue` with `E7504` (unproven `decreases`) and `E7501` (`P5` requires proven termination); `call_inf` MUST NOT receive LLVM `willreturn`; `-O0` and `-O2` must both diverge.
- **Actual (`dev@84a05d05`)**:
  - `luna check`: **exit 0** (0 diagnostics!)
  - `luna dump --emit llvm --opt-level 2`: `call_inf` and `main` receive `attributes #1 = { mustprogress nofree norecurse nosync nounwind willreturn memory(none) ... }` and delete the call to `inf_prefix_continue(5i32)`.
  - `-O0` native run: **hangs indefinitely (`TIMEOUT`)**
  - `-O2` native run: **exits with code `42`**

### Repro 2: Short-Circuit `and`/`or` Discarded RHS Mutations (Silent `asserts` Elision, `verified fn` Div-by-Zero, Infinite Loop `P5`)

Files:
- [`tmp/formals/deep-audit/round-84a05d05/arith3/shortcircuit_and_stale_env_assert_and_div0.fl`](../tmp/formals/deep-audit/round-84a05d05/arith3/shortcircuit_and_stale_env_assert_and_div0.fl)
- [`tmp/formals/deep-audit/round-84a05d05/arith3/shortcircuit_and_elides_assert_runtime.fl`](../tmp/formals/deep-audit/round-84a05d05/arith3/shortcircuit_and_elides_assert_runtime.fl)
- [`tmp/formals/deep-audit/round-84a05d05/arith3/shortcircuit_and_infinite_loop.fl`](../tmp/formals/deep-audit/round-84a05d05/arith3/shortcircuit_and_infinite_loop.fl)

```flurry
^attrs.purity.p5
pub verified fn stale_and_div0() -> i32 {
    var x: i32 = 1i32;
    let _ = true and do { x = 0i32; true };
    asserts x == 1i32;
    10i32 / x
}

pub fn call_stale() -> i32 {
    let _ = stale_and_div0();
    42i32
}

pub fn main() -> i32 {
    call_stale()
}
```

- **Expected**: `luna check` rejects `asserts x == 1i32` (statically false!) and `10i32 / x` (`E7503` div by zero); in non-verified code `asserts x == 1i32` MUST trap at runtime.
- **Actual (`dev@84a05d05`)**:
  - `stale_and_div0`: `luna check` **exit 0**; `-O0` run traps with **SIGILL (`rc=-4`)** on `10 / 0` (after eliding `asserts x == 1i32`); `-O2` run **exits with `42`** (deleted trapping call!).
  - `shortcircuit_or_stale_env_assert_and_div0` (`false or do { x = 0i32; true }`): `luna check` **exit 0**; `-O0` run **SIGILL (`rc=-4`)**; `-O2` run **exits with garbage `rc=232`**!
  - `shortcircuit_and_elides_assert_runtime`: `asserts x == 1i32` when `x == 0` is **silently elided**, exiting with `10` at both `-O0` and `-O2`!
  - `shortcircuit_and_infinite_loop` (`while i > 0 { decreases i; let _ = true and do { i = i + 1; true }; i = i - 1; }`): `luna check` **exit 0**; `-O0` **hangs (`TIMEOUT`)**; `-O2` **exits with `42`**!

### Repro 3: Effect Handler Arm Mutation Ignored by `ArithEnv`

File: [`tmp/formals/deep-audit/round-84a05d05/dyn_and_ptc/direct_effect_handler_verified.fl`](../tmp/formals/deep-audit/round-84a05d05/dyn_and_ptc/direct_effect_handler_verified.fl)

```flurry
^attrs.effects.direct_passing
effect ping() -> ();

pub verified fn handler_verified_div0() -> i32 {
    var x: i32 = 1i32;
    let _ = do {
        ping()#;
        asserts x == 1i32;
        10i32 / x
    }# {
        ping() => do {
            x = 0i32;
            ()
        },
    };
    0i32
}

pub fn main() -> i32 {
    handler_verified_div0()
}
```

- **Expected**: `luna check` MUST reject `asserts x == 1i32` and `10i32 / x` in `verified fn` because the enclosing `ping` handler mutates `x = 0i32`.
- **Actual (`dev@84a05d05`)**: `luna check` **exit 0**; `-O0` and `-O2` both **trap with SIGILL (`rc=-4`)** on `10 / 0` (and in `effect_handler_stale_env.fl`, both `asserts x == 1i32` inside and after `handle` are silently elided, returning `10` when `x == 0`!).

### Repro 4: Signed `INT_MIN / -1` and `INT_MIN % -1` Falsely Certified `P5` / `NO_TRAP_OR_UNWIND`

Files:
- [`tmp/formals/deep-audit/round-84a05d05/arith/signed_div_min_neg1_p5.fl`](../tmp/formals/deep-audit/round-84a05d05/arith/signed_div_min_neg1_p5.fl)
- [`tmp/formals/deep-audit/round-84a05d05/arith2/signed_rem_min_neg1_p5.fl`](../tmp/formals/deep-audit/round-84a05d05/arith2/signed_rem_min_neg1_p5.fl)

```flurry
^attrs.purity.p5
pub verified fn div_neg1(x: i64) -> i64 {
    x / -1i64
}

pub fn call_div_min() -> i32 {
    let _ = div_neg1(-9223372036854775807i64 - 1i64);
    42i32
}

pub fn main() -> i32 {
    call_div_min()
}
```

- **Expected**: `div_neg1` MUST NOT certify `NO_TRAP_OR_UNWIND` or `P5` unless either `x != i64.MIN` or `divisor != -1` is statically proven.
- **Actual (`dev@84a05d05`)**:
  - `luna check`: **exit 0** (for both `/` and `%`)
  - `-O0` native run: **SIGILL (`rc=-4`)** (runtime trap!)
  - `-O2` native run: **exits with `42`** (LLVM deletes the trapping call because `main` / `call_div_min` gets `willreturn nounwind memory(none)`!)

---

## Root Cause Analysis & Recommended Fix

1. **Loop `decreases` & `leading_guard` (`flow_behavior.rs:741-822, 1398-1467`)**:
   - In `inspect_loop_header`:
     - Require `expr_is_noop(body, then_branch)` in the `else { break; }` branch (L766-771) before recording `leading_guard` and advancing `start_idx = 1`.
     - Reject (do not recognize) `LoopDecreases` if ANY statement in `start_idx..idx` can execute `Continue(identity)` (even nested inside `If`/`Match`/`Block`/`EffectHandle`), OR better yet: always probe the **entire** loop body from `start_idx` (or from `0` after refining `leading_guard` only when `stmts[0]` is a pure guard), taking the ghost snapshot at `start_idx` before any prefix statement executes, so EVERY reachable back-edge in the loop is verified against `before_measures`.
2. **Short-circuit `And`/`Or` (`flow_behavior.rs:2301-2333`)**:
   - After walking `left` on `env`, compute `short_env = env.clone()` refined with `(left, false)` (for `And`) or `(left, true)` (for `Or`), and `r_env = env.clone()` refined with `(left, true)` (for `And`) or `(left, false)` (for `Or`), walk `right` on `&mut r_env`, and then **set `*env = short_env; env.join_with(&r_env);`**!
   - Also compute the result `ArithVal` conservatively from the post-evaluation environment (or join short-circuit constant with RHS `bool_val`), never from the stale pre-RHS `env`.
3. **`EffectHandle` / `EffectRequest` (`flow_behavior.rs:2382-2418`)**:
   - Pre-scan all handler arms of an `EffectHandle` with `scan_expr_locals` to collect all locals modified by any handler arm (`handler_modified`).
   - Push `handler_modified` onto an active handler-mutation stack while walking `computation`, and havoc all active `handler_modified` locals at every `EffectRequest` and every call inside `computation` (plus on exit from `EffectHandle`, join all handler arm environments / havoc `handler_modified` into `env`).
4. **Signed `DivideTrunc` / `RemainderTrunc` (`flow_behavior.rs:1880-1914`)**:
   - For signed integer types (`ty_dom.lo < Bound::Finite(0)`), require **both** `rv.is_nonzero || rv.interval.is_proven_nonzero()` **and** `(lv.interval.lo > ty_dom.lo || rv.interval.lo > Bound::Finite(-1) || rv.interval.hi < Bound::Finite(-1))` before setting `flow_elisions` or keeping `clears_no_trap = false`. Otherwise set `self.clears_no_trap = true` (and emit `UNPROVEN_PREDICATE` / `UNPROVEN_DIV_BY_ZERO` in `SafetyLevel::Verified`).
   - (Also note: `primitive_safe_arith_domain` in `arith_prover.rs:429-443` uses host `cfg!(target_pointer_width = "32")` instead of the target's pointer width; cross-compiling to 32-bit targets on a 64-bit host should use the target pointer width.)
