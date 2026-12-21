# Issue 0167: Outer Effect Abort (Capturing or Direct-Passing) Skips Aborting Live Inner `builtin.Continuation`, Permanently Leaking Suspended Stack Frames, Heap `Box`es, and Deadlocking `Mutex`es

- **Severity**: **Sev-0 (Permanent `Mutex` Deadlock, Unbounded Continuation-Stack Memory Leak, and Heap `Box`/Custom-Allocator Leak in 100% Safe Flurry)**
- **Status**: `Resolved` — capturing handler arms register `unconsumed_k_slot` in their OSDCU `DropFrame` and abort it on outer capturing/direct aborts, and thread `enclosing_unconsumed_ks` through nested lifted effect handlers/bodies (`compiler/fcu_iir/src/llvm_emit.rs`) so nested `DropCall`/`Local` moves of `k` atomically clear `*unconsumed_k_slot` and never double-abort `k`; verified at O0 & O2 by `soundness_wave14_e2e::wave14_0167_outer_effect_abort_aborts_inner_continuation`.
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/llvm_emit.rs`:
    - `PendingCapturingHandler` (`L3075–3080`, `L3274–3305`) — `unconsumed_k_slot` is only aborted on normal arm exit (`if !hdl_ctx.terminated`), never registered in the handler's OSDCU `DropFrame` and never checked in `emit_abort_unwind` (`L11354–11378`)!
- **Authoritative Spec Citations**:
  - `docs/algebraic-effect-and-delimited-continuation/effect-abi.md` & `docs/resource-management/drop-elaboration.md`:
    - Dropping or unwinding a live one-shot `builtin.Continuation` (`k`) MUST invoke `flurry_cont_abort(k)` so every suspended frame's OSDCU `DropFrame` runs in LIFO order and the suspended stack is returned to its pool.

---

## Summary

When a capturing effect handler arm holds an unconsumed inner continuation `k: builtin.Continuation` (whose suspended stack frame owns `MutexGuard`, `Box`, `Tracked`, etc.) and invokes an **outer effect** (`outer_bail()#`, shadowed `ping()#`, or direct-passing `outer_direct()#`) that aborts without resuming the inner handler arm:

1. In `compiler/fcu_iir/src/llvm_emit.rs:3078–3079`, `PendingCapturingHandler` stores `k_val` in `unconsumed_k_slot`, and only emits `if rem_k != null { flurry_cont_abort(rem_k) }` at `L3280–3295` **on normal non-aborting return of `arm.body` (`if !hdl_ctx.terminated`)**.
2. Neither the capturing handler thunk's **OSDCU `DropFrame`** (used when an outer capturing handler aborts) nor **`emit_abort_unwind`** (`L11354–11378`, used when an outer direct-passing handler executes a non-local `return`) checks or aborts `unconsumed_k_slot`!
3. As a result, while locals declared inside the inner handler arm itself (`inner_t`, `g2`) ARE dropped on outer abort, **`k` is NEVER aborted**:
   - Every `MutexGuard` held inside `k`'s suspended frame is **permanently deadlocked** (`try_lock()` returns `WouldBlock`).
   - Every `Box` / `Vec` / custom-allocator object held inside `k`'s suspended frame is **permanently leaked** (`DEALLOCS == 0`).
   - `k`'s entire heap/pool-allocated continuation stack is **permanently leaked**.

---

## Minimal Self-Contained Repros (All 5 Verified on `luna-s1-wave12` / `77e1eeba`)

### Repro 1 — Two-Effect Capturing Abort Permanently Deadlocks Inner `Mutex` (`O0=99 | O2=99`)
File: `tmp/formals/deep-audit/round-84a05d05/w42/w42_35b_two_effect_capturing_abort_mutex.fl`

```flurry
use std.sync.Mutex;

effect inner_eff(catch k: builtin.Continuation) -> i32;
effect outer_bail(catch k: builtin.Continuation) -> i32;

fn run(m1: *Mutex<i32>) -> i32 {
    do {
        do {
            let g1 = m1.lock();
            let v = inner_eff()#;
            v + g1.as_ptr().*
        }# {
            inner_eff(k) => {
                -- `outer_bail()#` aborts while `k` (holding `g1`) is live!
                let x = outer_bail()#;
                let _ = k;
                x
            },
        }
    }# {
        outer_bail(k) => {
            let _ = k;
            40
        },
    }
}

fn main() -> i32 {
    var m1 = Mutex<i32>.new(1);
    let _ = run(m1.ref);
    m1.try_lock() match {
        _! => 42,
        error _ => 99,
    }
}
```
- **Expected**: `42` (`m1` unlocked when `k` is unwound by `outer_bail` abort).
- **Actual (`luna-s1-wave12`)**: `--opt-level 0`: **`99`** | `--opt-level 2`: **`99`** (`m1` permanently deadlocked!).

### Repro 2 — Outer Direct-Passing Non-Local `return` Permanently Deadlocks Inner `Mutex` (`O0=99 | O2=99`)
File: `tmp/formals/deep-audit/round-84a05d05/w42/w42_35c_direct_abort_drops_inner_k_mutex.fl`
- `outer_direct() => { return 40; }` aborts inner capturing handler arm while `k` holds `m1.lock()` -> **`O0=99 | O2=99`**.

### Repro 3 — Shadowed Capturing Effect Abort Drops `m2` (Arm Local) but Deadlocks `m1` (Inside `k`)
- `w42_35_nested_capturing_handler_abort_mutex.fl`: `ok1 == 0, ok2 == 1` -> **`O0=1 | O2=1`** (expected `42`).
- `w42_34_nested_capturing_handler_abort_drop.fl`: `DROPS == 1` instead of `2` -> **`O0=10 | O2=10`** (expected `42`).

### Repro 4 — Custom-Allocator `Box` Inside `k` Permanently Leaked (`DEALLOCS == 0`, `O0=0 | O2=0`)
File: `tmp/formals/deep-audit/round-84a05d05/w42/w42_35e_two_effect_box_alloc_leak.fl`
- `Box<i32, .A = TrackAlloc, .allocator = a>` inside inner `do` body is never dropped when `outer_bail()#` aborts (`DEALLOCS == 0`, **`O0=0 | O2=0`** instead of `42`).

---

## Z3 Formal Proof

Verified by `tmp/formals/deep-audit/round-84a05d05/w42/verify_w42_soundness.py`:
- **`[0167-CAP-ABORT]`** & **`[0167-DIRECT-ABORT]`**: SAT counterexamples proving both outer capturing unwind (OSDCU) and outer direct-passing unwind (`emit_abort_unwind`) skip `flurry_cont_abort(unconsumed_k_slot)`.
- **`[0167-FIX]`**: UNSAT once `unconsumed_k_slot` is aborted (with null-clear before call for exact-once safety) in BOTH OSDCU handler unwind and `emit_abort_unwind`.

---

## Recommended Fix

In `compiler/fcu_iir/src/llvm_emit.rs`:
1. **Emit an exact-once helper `emit_abort_unconsumed_k(ctx, cr)`**: loads `rem_k` from `cr.unconsumed_k_slot`, branches if `rem_k != null`, **stores `null` into `cr.unconsumed_k_slot` BEFORE calling `flurry_cont_abort(rem_k)`** (so nested/re-entrant aborts can never double-abort `k`).
2. **Wire `unconsumed_k_slot` into BOTH unwind paths of `PendingCapturingHandler`**:
   - **Direct-passing abort (`emit_abort_unwind`, `L11354–11378`)** and **handler non-local `return`/`break`/`continue` (cf. `0166`)**: if `ctx.capturing_resume` is `Some(cr)`, call `emit_abort_unconsumed_k(ctx, cr)` after running inner arm-local cleanups (in LIFO order — arm locals created inside the handler drop first, then `k` aborts!).
   - **Capturing unwind (OSDCU `DropFrame` of `PendingCapturingHandler`)**: include `k_local` / `unconsumed_k_slot` as the outermost entry in the handler thunk's OSDCU cold drop thunk so an outer capturing abort unwinds inner arm locals LIFO and then calls `flurry_cont_abort(rem_k)` if `rem_k != null` (clearing `unconsumed_k_slot = null` first)!
3. Add `-O0` and `-O2` E2E tests covering all 5 repros above plus a normal-resume control (ensuring resumed `k` is NEVER aborted).
