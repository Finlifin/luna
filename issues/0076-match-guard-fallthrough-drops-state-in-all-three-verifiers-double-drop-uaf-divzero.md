# Issue 0076: `ExprView::Match` Ignores Match-Guard Fallthrough State Across All Three `fcu_verify` Passes — 100% Safe Double-Drop, Heap UAF, `Linear` Double-Consumption, and `verified fn` Div-by-Zero

- **Severity**: Critical (Sev-0 Memory Safety, Linearity Violation & Formal Verification Unsoundness)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `dev@84a05d05`)
- **Affected Subsystem**: `compiler/fcu_verify/src/`
  - `affine_cleanup.rs` (`ExprView::Match`, `L1290–1350`)
  - `memory_effects.rs` (`ExprView::Match`, `L2955–3007`)
  - `flow_behavior.rs` (`ExprView::Match`, `L1667–1720`)
- **Authoritative Spec Citations**:
  - `docs/control-flow/pattern-matching/index.md` (match arms are evaluated sequentially; when arm `i`'s pattern matches and its guard evaluates to `false`, any side effects/moves performed by arm `i`'s guard have ALREADY occurred before arm `i + 1` is tested)
  - `docs/resource-management/once-clone-copy.md` (non-`Copy` values moved at most once; `Linear` values consumed exactly once)
  - `docs/resource-management/memory-effects.md` (invalidated views must be rejected along all reachable paths)
  - `docs/program-verification/safety.md` (`verified fn` must never elide a reachable division-by-zero trap)

---

## Summary

All three CFG verification passes in `compiler/fcu_verify` analyze `ExprView::Match` by cloning a **frozen pre-match `base` state** for every arm independently:

```rust
let base_state = state.clone();
for arm in arms {
    let mut arm_state = base_state.clone();
    ...
    if arm.guard.is_some() {
        self.check_expr(&mut arm_state, arm.guard);
    }
    ...
    self.check_expr(&mut arm_state, arm.body);
}
```

When arm `i` has a match guard (`pat if guard => body`) that evaluates to `false` at runtime, execution **falls through to arm `i + 1` AFTER `guard` has already executed** (with all of `guard`'s moves, drops, allocations/reallocations, kills, and mutations committed!). Because NONE of the three passes joins the guard-false exit state into `base` before checking arm `i + 1`, EVERY single invariant enforced by `fcu_verify` is completely broken in **100% safe Flurry code**:

1. **`affine_cleanup.rs:1290–1350` — Safe Double-Drop, Heap UAF + Double-Free, Scrutinee-Payload UAF, and `Linear` Double-Consumption**:
   - Moving an outer local (`v: Vec<i32>` or `t: Tracked`) inside arm 0's guard (`1i32 if drop_vec_return_false(v) => ...`) drops and frees `v`, returns `false`, and falls through to arm 1, where `affine_cleanup` still believes `v` is `InitState::Live`!
   - Arm 1 reads the freed buffer (`run O0/O2: rc=99`), triggers **`Drop` TWICE (`c.drops == 2`)**, and double-frees `v`!
   - Even moving a **scrutinee payload** in a guarded pattern (`opt match { x? if drop_and_fail(x) => 0, y? => y.get(0) ... }`) moves and drops `x` in arm 0's guard, returns `false`, and arm 1 re-binds the ALREADY FREED `Vec` as `y?` (`run O0/O2: rc=88`)!
   - Moving a **`Linear` resource** in arm 0's guard (`1i32 if spend_and_fail(t) => 0, _ => consume(t)`) consumes the exact same `Linear` value **TWICE** (`run O0/O2: rc=42`)!
2. **`memory_effects.rs:2955–3007` — Safe `Slice<i32>` Heap UAF Bypassing `E7302`**:
   - Arm 0's guard calls `v.push(...)` (reallocating `v` and firing `kill(self.buffer())`), returns `false`, and falls through to arm 1, which still sees `sl: Slice<i32>` as valid and reads freed memory (`run O0/O2: rc=99`)!
3. **`flow_behavior.rs:1667–1720` (`arith_prover`) — `verified fn` Division-by-Zero Trap (`SIGILL`)**:
   - Arm 0's guard mutates `d = 0` via `zero_and_fail(d.ref)`, returns `false`, and falls through to arm 1, where `flow_behavior` still thinks `d == 10 != 0` and certifies `verified fn bad_div` (`100 / d`) with `NO_TRAP_OR_UNWIND` → **`SIGILL (rc=132)` at both O0 and O2**!

---

## Minimal Self-Contained Repros

All 6 repros live in `tmp/formals/deep-audit/round-84a05d05/w5_probes/`:

### Repro 1: Safe Double-Drop (`match_guard_double_drop_and_uaf.fl`)
```flurry
struct Counter { drops: i32 }
struct Tracked { ctr: *Counter, id: i32 }

impl Drop for Tracked {
    fn drop(*self) {
        self.ctr.*.drops.* = self.ctr.*.drops.* + 1i32;
    }
}

fn consume_and_fail(t: Tracked) -> bool {
    let _ = t;
    false
}

pub fn main() -> i32 {
    var c = Counter { drops: 0i32 };
    let t = Tracked { ctr: c.ref, id: 7i32 };
    let k: i32 = 1i32;
    let _ = k match {
        1i32 if consume_and_fail(t) => 10i32,
        _ => {
            let _ = t;
            20i32
        },
    };
    c.drops
}
```

### Repro 2: Safe `Vec<i32>` Heap UAF + Double-Free (`match_guard_vec_heap_uaf_double_free.fl`)
```flurry
use std.collections.Vec;

fn drop_vec_return_false(v: Vec<i32>) -> bool {
    let _ = v;
    false
}

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(42i32);
    let k: i32 = 1i32;
    k match {
        1i32 if drop_vec_return_false(v) => 1i32,
        _ => {
            var v2 = Vec<i32>.new();
            v2.push(99i32);
            let x = v.get(0usize) match { n? => n, null => 0i32 };
            let _ = v2;
            x
        },
    }
}
```

### Repro 3: Safe Scrutinee-Payload Heap UAF (`match_guard_scrutinee_payload_uaf.fl`)
```flurry
use std.collections.Vec;

fn drop_and_fail(v: Vec<i32>) -> bool {
    let _ = v;
    false
}

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(42i32);
    let opt: ?Vec<i32> = v;
    opt match {
        x? if drop_and_fail(x) => 0i32,
        y? => {
            var v2 = Vec<i32>.new();
            v2.push(88i32);
            let r = y.get(0usize) match { n? => n, null => 0i32 };
            let _ = v2;
            r
        },
        null => 1i32,
    }
}
```

### Repro 4: Safe `Linear` Double-Consumption (`match_guard_linear_double_consume.fl`)
```flurry
struct Ticket { val: i32 }
impl Linear for Ticket {}

fn spend_and_fail(t: Ticket) -> bool {
    let Ticket { val } = t;
    val == 999i32
}

pub fn main() -> i32 {
    let t = Ticket { val: 42i32 };
    let k: i32 = 1i32;
    k match {
        1i32 if spend_and_fail(t) => 0i32,
        _ => {
            let Ticket { val } = t;
            val
        },
    }
}
```

### Repro 5: `memory_effects.rs` Safe `Slice<i32>` Heap UAF (`match_guard_mem_effect_slice_uaf.fl`)
```flurry
use std.collections.Vec;

fn grow_and_fail(v: *Vec<i32>) -> bool {
    var i: i32 = 0i32;
    while i < 1000i32 {
        v.push(i + 100i32);
        i = i + 1i32;
    }
    false
}

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(42i32);
    let sl = v.as_slice();
    let k: i32 = 1i32;
    k match {
        1i32 if grow_and_fail(v.ref) => 0i32,
        _ => {
            let x = sl.get(0usize) match { n? => n, null => 0i32 };
            if x == 42i32 { 0i32 } else { 99i32 }
        },
    }
}
```

### Repro 6: `flow_behavior.rs` `verified fn` Stale Divisor Trap (`match_guard_arith_stale_div_zero.fl`)
```flurry
fn zero_and_fail(p: *i32) -> bool {
    p.* = 0i32;
    false
}

verified fn bad_div(k: i32) -> i32 {
    var d: i32 = 10i32;
    k match {
        1i32 if zero_and_fail(d.ref) => 0i32,
        _ => 100i32 / d,
    }
}

pub fn main() -> i32 {
    bad_div(1i32)
}
```

### Formal Z3 Counterexample
Script: `tmp/formals/deep-audit/round-84a05d05/verify_w5_soundness.py`
```text
[Issue 0076: match-guard fallthrough UAF/double-drop counterexample] sat [guard0_ran = True,
 guard0_returned = False,
 guard0_moved_v = True,
 arm1_ran = True,
 arm1_uses_v = True,
 verifier_propagates_guard_false_to_arm1 = False]
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (`dev@84a05d05`) and clean sysroot `tmp/formals/deep-audit/round-84a05d05/library`:

- **Expected**:
  - Repros 1–4: rejected with `E7401` (use of conditionally moved local / scrutinee payload moved in guarded arm).
  - Repro 5: rejected with `E7302` (use of invalidated memory view `sl` after `Vec.push` in earlier guard).
  - Repro 6: rejected by `verified fn` verification (divisor `d` may be `0` after arm 0's guard).
- **Actual**:

| Repro | `luna check` | `run --opt-level 0` | `run --opt-level 2` |
|---|---|---|---|
| `match_guard_double_drop_and_uaf.fl` | `rc=0` | `rc=2` (double `Drop`!) | `rc=2` (double `Drop`!) |
| `match_guard_vec_heap_uaf_double_free.fl` | `rc=0` | `rc=99` (UAF + double free!) | `rc=99` (UAF + double free!) |
| `match_guard_scrutinee_payload_uaf.fl` | `rc=0` | `rc=88` (scrutinee UAF!) | `rc=88` (scrutinee UAF!) |
| `match_guard_linear_double_consume.fl` | `rc=0` | `rc=42` (`Linear` spent 2×!) | `rc=42` (`Linear` spent 2×!) |
| `match_guard_mem_effect_slice_uaf.fl` | `rc=0` | `rc=99` (`Slice` UAF!) | `rc=99` (`Slice` UAF!) |
| `match_guard_arith_stale_div_zero.fl` | `rc=0` | `SIGILL (rc=132)` | `SIGILL (rc=132)` |

---

## Root Cause & Recommended Fix

In **all three** passes (`affine_cleanup.rs`, `memory_effects.rs`, `flow_behavior.rs`), maintain a **running `fallthrough_state`** (initialized to the pre-match `state`) instead of cloning an immutable `base`:

1. For each arm `i`:
   - Start `arm_state` from `fallthrough_state.clone()`.
   - If `arm.guard.is_some()`:
     - Evaluate `arm.guard` on `&mut arm_state` (note: in `affine_cleanup.rs`, a pattern on a guarded arm must NOT move a non-`Copy` scrutinee payload if the guard can fail — either forbid moving non-`Copy` bindings in guarded patterns or propagate `scrut_local` as moved into `fallthrough_state` so subsequent arms cannot re-move or drop it, and ensure codegen does not double-drop on guard-false!).
     - Snapshot the guard-false state (`guard_false_state`, popping the arm's pattern scope with dropck if the guard did not diverge; in `flow_behavior.rs`, refine `guard_false_state` with `guard == false` only if `guard` is pure, and otherwise join `fallthrough_state` with `guard_false_state` without assuming the guard didn't run!).
     - Update `fallthrough_state` by **joining** `fallthrough_state` (pattern didn't match → guard skipped) with `guard_false_state` (pattern matched → guard ran and returned `false`), so arm `i + 1` soundly sees every move, kill, generation bump, and mutation that arm `i`'s guard may have executed!
   - Continue evaluating `arm.body` on `arm_state` (refined with `guard == true` in `flow_behavior.rs` if pure) and join into the match exit `merged_state`.
2. Also audit `compiler/fcu_iir/src/lower.rs` for guarded pattern bindings: if a guarded arm moves a non-`Copy` scrutinee payload into pattern bindings before running the guard, confirm whether guard-false drops the moved bindings (which would destroy the scrutinee before arm `i + 1` even runs!) — matching `docs/control-flow/pattern-matching/index.md` requires either disallowing by-value moves of non-`Copy` scrutinee payloads before a fallible guard or borrowing/peeking them during the guard.
