# Issue 0259: Effect Handler Diverging Arm Skips Outer-Local Move Verification and Guard-Failure State Propagation

- **Severity**: Sev-0 (Missing `E7406` / `E7401` affine verification diagnostic resulting in duplicate moves and duplicate `Drop` calls)
- **Status**: Resolved on branch `swarm/fix-verify` (`EffectHandle` validates `arm.guard` outer moves immediately and propagates guard-false outer-local state to subsequent arms and `joined_exit`, and `EffectResume` validates outer moves for all repeatable non-`DirectPassing` handler arms before resuming).
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/affine_cleanup.rs:2924-3003` (`ExprView::EffectHandle` Phase 4 handler arm loop skips `verify_handler_arm_moves` and `joined_exit` when `arm_diverged == true`, and drops failing-guard moves before subsequent arms / post-handle state)

## Authoritative Specification
- `docs/resource-management/once-clone-copy.md` & `docs/algebraic-effect-and-delimited-continuation/index.md`:
  - A repeatable effect handler arm may execute zero, one, or multiple times; moving an outer affine (`Once`) local without reinitializing it must be rejected (`E7406`).
  - A handler arm guard executes before the arm body; if the guard evaluates to `false`, any moves performed during guard evaluation have already occurred and must remain reflected in subsequent arms and post-handle control flow (`E7401` / `E7406`).

## Minimal Self-Contained Repros

### Repro A — Guard Moves Outer Local Before Diverging Arm Body (`w80_2a_effect_handler_guard_diverge_move.fl`)
```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct Track {
    id: u64,
}
impl Drop for Track {
    fn drop(*self) -> void {
        let _ = DROPS.fetch_add(self.id.*, AtomicOrdering.seq_cst);
    }
}

effect ping(n: u64) -> u64;

fn consume_false(t: Track) -> bool {
    let _ = t;
    return false;
}

fn check_guard_diverge() -> u64 {
    let outer = Track { id: 10u64 };
    let _ = do {
        let _ = ping(1u64)#;
        0u64
    }# {
        ping(_n) if consume_false(outer) => return 99u64,
        ping(n) => resume(n),
    };
    let _second = outer;
    return DROPS.load(AtomicOrdering.seq_cst);
}

fn main() -> i32 {
    let _ = check_guard_diverge();
    return DROPS.load(AtomicOrdering.seq_cst).as(i32);
}
```

### Repro B — Handler Arm Moves Outer Local, Resumes Continuation, Then Diverges (`w80_2b_effect_handler_resume_diverge_move.fl`)
```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct Track {
    id: u64,
}
impl Drop for Track {
    fn drop(*self) -> void {
        let _ = DROPS.fetch_add(self.id.*, AtomicOrdering.seq_cst);
    }
}

effect ping(n: u64) -> u64;

fn check_resume_then_return() -> u64 {
    let outer = Track { id: 10u64 };
    let _ = do {
        let a = ping(1u64)#;
        let b = ping(2u64)#;
        a + b
    }# {
        ping(n) => {
            let _moved = outer;
            resume(n);
            return 0u64;
        },
    };
    return 1u64;
}

fn main() -> i32 {
    let _ = check_resume_then_return();
    return DROPS.load(AtomicOrdering.seq_cst).as(i32);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra1 --sysroot tmp/formals/deep-audit/library-s1-astra1`:
- **Expected**: `luna check` must reject both repros with `E7406` (affine local `outer` moved inside a repeatable effect handler arm / guard without reinitialization) and/or `E7401` (use of conditionally moved local `outer`).
- **Actual**:
  - Repro A: `luna check` exits `0`; compiled binary exits **`O0=20 | O2=20`** (`Track(10)` dropped twice: once inside arm 1's failing guard, and a second time after `handle`).
  - Repro B: `luna check` exits `0`; compiled binary exits **`O0=30 | O2=30`** (`Track(10)` dropped three times: on the first `ping(1)#`, on the second `ping(2)#` after `resume(1)`, and a third time at enclosing function exit).

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w80_wave20/verify_w80_soundness.py::verify_0259_effect_handler_diverging_arm_moves`:
- Case A counterexample: `[guard_moves_outer = True, guard_result = False, body_diverges = True]` — `verify_handler_arm_moves` is skipped while guard fallthrough leaves `outer` moved.
- Case B counterexample: `[effect_invocations = 2, arm_moves_before_resume = True, arm_diverges_after_resume = True, outer_moves = 3]`.

## Root Cause Analysis
In `compiler/fcu_verify/src/affine_cleanup.rs:2969-3002`:
```rust
if arm.guard.is_some() {
    self.check_expr(&mut arm_state, arm.guard);
}
self.check_expr(&mut arm_state, arm.body);
...
let arm_diverged = arm_state.diverged;
if !arm_diverged {
    self.verify_handler_arm_moves(
        &pre_arm_locals,
        &arm_state.locals,
        &already_reported,
        arm.body,
    );
}
```
1. **Guarding `verify_handler_arm_moves` by `if !arm_diverged` is unsound** whenever (a) `arm.guard` moved an outer local before returning `false` (the diverging `arm.body` never executes, yet `arm_state.diverged` suppresses the check), or (b) `arm.body` executed `resume(...)` (which re-enters `computation` and can invoke the same handler arm again) before reaching a diverging tail (`return` / `break` / `continue`).
2. **Guard-failure state is discarded**: each arm starts from an unmodified `base_state.clone()` (`line 2929`), and a diverging arm is excluded from `joined_exit` (`line 2995`), so moves performed in `arm.guard` are invisible to later arms and to code following `EffectHandle`.

## Recommended Fix
1. Always validate `arm.guard` independently (checking outer-local moves via `verify_handler_arm_moves` regardless of whether `arm.body` diverges, and joining guard-false state into subsequent arms and `joined_exit`).
2. Inside `EffectResume`, verify that no outer non-`Copy` local has been moved without reinitialization *at the point of `resume`* (before control re-enters the handled computation), so a diverging tail after `resume(...)` cannot hide an earlier move.
