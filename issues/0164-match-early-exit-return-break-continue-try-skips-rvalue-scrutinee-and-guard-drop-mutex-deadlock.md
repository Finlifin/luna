# Issue 0164: Early Exits (`return`, `break`, `continue`, `!`) Inside `match` Arm Bodies or Guards Skip Dropping Rvalue Scrutinees and Wildcard Fields — Permanent `Mutex` Deadlock & Heap Leak

- **Severity**: **Sev-0 (Universal Resource Leak, Heap Memory Leak, and Permanent `Mutex` Deadlock in 100% Safe Idiomatic Flurry)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `sound/fixes@77e1eeba` / `luna-s1-wave12` with `--sysroot library-s1-wave12`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/llvm_emit.rs`:
    - `IirInstView::Return` (`L5363–5405`)
    - `IirInstView::Break` (`L5286–5293`)
    - `IirInstView::Continue` (`L5294–5301`)
    - `IirInstView::CleanupScope` (`L8674–8687`)
    - `IirInstView::Match` guard/wildcard drop placement (`L5540–5571`)
  - `compiler/fcu_iir/src/lower.rs`:
    - `ExprView::Match` temporary scrutinee `CleanupScope` & `per_arm_temp_drop` (`L5108–5194`)
- **Authoritative Spec Citations**:
  - `docs/resource-management/drop-elaboration.md` & `docs/resource-management/bindings.md`:
    - Every temporary owning a `Drop` resource (including rvalue `match` scrutinees and discarded wildcard sub-patterns) must run `Drop` along **every** control-flow exit path, including `return`, `break`, `continue`, and `!`/`?` propagation, whether triggered inside a `match` arm body or a `match` guard.

---

## Summary

Even the simplest, most idiomatic 4-line Flurry `match` with an early `return`, `break`, `continue`, or `!` silently leaks the rvalue scrutinee's `Drop` (causing **permanent `Mutex` deadlock** and **unconditional heap leaks**) at both `--opt-level 0` and `--opt-level 2`:

```flurry
fn arm_ret_try_lock(m: *Mutex<i32>) -> i32 {
    m.try_lock() match {
        _! => { return 7; },
        error _ => 0,
    }
}
```

### Root Cause (Two Coupled Defects in `fcu_iir`)

1. **Defect A — `IirInstView::Return`, `Break`, and `Continue` Never Flush Synthetic Temporary `CleanupScope`s (`llvm_emit.rs:5286–5405`, `L8674–8687`)**:
   - In `lower.rs:5108–5191`, `ExprView::Match` binds a non-`Local` `Drop`-owning scrutinee into a synthetic temporary local (`tmp = self.alloc_temp_local(v_ty)`) and wraps either `match_id` (`L5181`) or non-moving arm bodies (`L5140`) in `IirOp::CleanupScope { body, drops: [drop(tmp)] }`.
   - Because `tmp` is synthesized during `fcu_iir` lowering, `fcu_verify/src/affine_cleanup.rs` never sees `tmp` and never attaches `drop(tmp)` to `return`/`break`/`continue`/`!` operands inside the `match`.
   - In `llvm_emit.rs:8675`, `IirInstView::CleanupScope` pushes `drops` onto `ctx.active_cleanup_scopes`, and executes `drops` after `body` **only when `!ctx.terminated` (normal fallthrough)**.
   - While `EffectResume` (`L8633`, `L8656`), `emit_abort_unwind` (`L11355`), and handler `early_return_target` (`L5337`) flush `ctx.active_cleanup_scopes`, **normal `IirInstView::Return` (`L5363–5405`), `IirInstView::Break` (`L5286–5293`), and `IirInstView::Continue` (`L5294–5301`) NEVER flush synthetic temp `CleanupScope`s**!
   - Thus ANY `return`, `break`, `continue`, or `!` (which lowers to `Return`) inside ANY `match` arm body or guard skips `drop(tmp)` completely!

2. **Defect B — `per_arm_temp_drop` Leaves `tmp` Unprotected During `arm.guard` (`lower.rs:5129–5147`, `llvm_emit.rs:5540–5554`)**:
   - When `per_arm_temp_drop == true` (e.g., `(m.lock(), b) match { (_, b) if guard => ..., _ => ... }`), `lower.rs` does NOT wrap `match_id` in `CleanupScope(drop(tmp))`, and only wraps non-moving arm bodies (`!*arm_moves`) while leaving moving arms to `emit_wild_drop_cleanups` (`llvm_emit.rs:5553`) which executes **after** `arm.guard` returns `true`.
   - Consequently, if `arm.guard` exits early via `return`, `break`, `continue`, or `!`, **nothing** drops the unmoved wildcard fields of `tmp` (or `tmp` itself)! Note that `E7401` statically forbids moving non-`Copy` bindings inside a `match` guard, so `tmp` (and any non-moved wildcard fields) is guaranteed live on any guard early exit.

---

## Minimal Self-Contained Repros (All 11 Verified on `luna-s1-wave12` / `77e1eeba`)

### Repro 1 — Idiomatic `m.try_lock() match { _! => return 7, ... }` Permanent `Mutex` Deadlock (`O0=99 | O2=99`)
File: `tmp/formals/deep-audit/round-84a05d05/w40/w40_55_match_arm_return_err_ok_mutex.fl`

```flurry
use std.sync.Mutex;

fn arm_ret_try_lock(m: *Mutex<i32>) -> i32 {
    m.try_lock() match {
        _! => { return 7; },
        error _ => 0,
    }
}

fn main() -> i32 {
    var m = Mutex<i32>.new(1);
    let r = arm_ret_try_lock(m.ref);
    m.try_lock() match {
        _! => if r == 7 { 42 } else { r },
        error _ => 99,
    }
}
```
- **Expected**: `42` (lock released on `return 7`).
- **Actual (`luna-s1-wave12`)**: `--opt-level 0`: **`99`** | `--opt-level 2`: **`99`** (`Mutex` permanently deadlocked!).

### Repro 2 — Optional Match `get_opt(m) match { _? => return 7, ... }` Permanent `Mutex` Deadlock (`O0=99 | O2=99`)
File: `tmp/formals/deep-audit/round-84a05d05/w40/w40_54_match_arm_return_opt_some_mutex.fl`
- **Actual**: **`O0=99 | O2=99`**.

### Repro 3 — Direct Rvalue `m.lock() match { _ => return 7 }` Permanent `Mutex` Deadlock (`O0=99 | O2=99`)
File: `tmp/formals/deep-audit/round-84a05d05/w40/w40_51_match_arm_return_whole_mutex.fl`
- **Actual**: **`O0=99 | O2=99`**.

### Repro 4 — Tuple Wildcard Arm Body `return`, `!`, `break` Permanent `Mutex` Deadlocks (`O0=99 | O2=99`)
- `w40_50_match_arm_body_return_wild_rvalue.fl`: `(m.lock(), 2) match { (_, b) => { return b; } }` -> **`O0=99 | O2=99`**.
- `w40_52_match_arm_try_prop_wild_mutex.fl`: `(m.lock(), 2) match { (_, b) => { let x = fail_now()!; b + x } }` -> **`O0=99 | O2=99`**.
- `w40_53_match_arm_break_wild_mutex.fl`: `(m.lock(), 2) match { (_, _) => { i = 1; break; } }` -> **`O0=99 | O2=99`**.

### Repro 5 — Custom-Allocator `Box` Heap Leak (`O0=7 | O2=7`, `DEALLOCS == 0` vs expected `1`)
File: `tmp/formals/deep-audit/round-84a05d05/w40/w40_59b_match_box_return_alloc_leak.fl`
- `Box<i32, .A = TrackAlloc, .allocator = a>.new(42) match { _! => { return 7; }, error _ => 0 }` -> `DEALLOCS == 0` (**`O0=7 | O2=7`** instead of `42`).

### Repro 6 — `match` Guard Early Exits (`return`, `!`, `break`, `continue`) Skip Scrutinee & Wildcard Drops
- `w40_43_match_guard_return_whole_scrutinee.fl`: `m.lock() match { _ if (if true { return 7; } else { true }) => 1, _ => 2 }` -> **`O0=99 | O2=99`** (permanent deadlock).
- `w40_35b_match_guard_return_mutex.fl`: `(m.lock(), 2) match { (_, b) if (if b == 2 { return 7; } else { true }) => 1, _ => 2 }` -> **`O0=99 | O2=99`** (permanent deadlock).
- `w40_44_match_guard_try_prop_rvalue_drop.fl`: `(m.lock(), 2) match { (_, b) if fail_now()! => b, _ => 0 }` -> **`O0=99 | O2=99`** (permanent deadlock).
- `w40_34b_match_guard_return_rvalue_drop.fl`: `make_pair() match { (_, b) if ... return 7 ... }` -> **`O0=17 | O2=17`** (`DROPS == 1` instead of `2`).
- `w40_36b_match_guard_break_rvalue_drop.fl`: `break` in guard -> **`O0=1 | O2=1`** (`DROPS == 1` instead of `2`).
- `w40_46_match_guard_continue_rvalue_drop.fl`: `continue` in guard -> **`O0=2 | O2=2`** (`DROPS == 2` instead of `4`).

*(Control: `w40_49_match_guard_return_local_scrutinee.fl` with a user local `let g = m.lock(); g match { ... }` passes `O0=42 | O2=42`, confirming this is specifically synthetic temp `CleanupScope` + guard cleanup!)*

---

## Z3 Formal Proof

Verified by `tmp/formals/deep-audit/round-84a05d05/w40/verify_w40_soundness.py`:
- **`[0164-LEAK-BODY]` / `[0164-LEAK-ARM-RET]` / `[0164-LEAK-GUARD]`**: SAT counterexamples across both `arm.body` and `arm.guard` early exits (`return`, `break`, `continue`, `!`).
- **`[0164-FIX]`**: UNSAT once synthetic temp `CleanupScope`s are flushed on `Return`/`Break`/`Continue` (scoped by loop depth and deduplicated against user-local cleanups) and `tmp` / wild drops remain active during `arm.guard`.

---

## Recommended Fix

1. **Tag active `CleanupScope` frames in `FnEmitCtx` (`fcu_iir/src/llvm_emit.rs`) with `(drops: Vec<IirId>, loop_depth: u32, is_synthetic_temp: bool)`** (or detect synthetic temp locals `local.index() >= user_local_count` / mark synthetic `CleanupScope`s explicitly):
   - On **`IirInstView::Return`**: after evaluating `val` (which already drops user locals via `affine_cleanup`'s `CleanupScope`), flush all enclosing **synthetic temp** `CleanupScope` drops in reverse LIFO order (deduplicating via `already_dropped` so user locals are never double-dropped!).
   - On **`IirInstView::Break(label)`** and **`IirInstView::Continue(label)`**: flush all enclosing **synthetic temp** `CleanupScope` drops whose `loop_depth >= target_loop_depth` (or pushed inside the exited loop body) in reverse LIFO order before `build_br(exit_bb / hdr_bb)`.
2. **Protect `arm.guard` when `per_arm_temp_drop == true` (`fcu_iir/src/lower.rs:5129–5147` & `llvm_emit.rs:5540–5554`)**:
   - In `Match`, while evaluating `arm.guard`, either push `arm_wild_list` (for moving arms, where `b` is already bound and dropped by `affine_cleanup` on early exit, while wildcard slots `_` are only dropped by `arm_wild_list`) or `drop(tmp)` (for non-moving arms) onto the active synthetic cleanup stack so any early exit (`return`/`break`/`continue`/`!`) inside `arm.guard` drops the unmoved fields / `tmp` cleanly, and pop it immediately after `arm.guard` completes (so normal fallthrough to `arm_body` or `next_fail_bb` never double-drops!).
3. Add E2E `-O0` and `-O2` tests in `compiler/luna/tests/` covering all 11 repros above plus local-scrutinee and normal-fallthrough no-double-drop controls.
