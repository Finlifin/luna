# Issue 0228: `inline_effects::UnitCloner` Fails to Clear `in_handler_arm` Inside `Closure`, Splicing Enclosing `Drop`s into Closure `return` (100%-Safe `for`-Loop `SIGSEGV` & Triple-Drop)

- **Severity**: **Sev-0 (100%-Safe Live `SIGSEGV`, O0-vs-O2 Divergence, and Live Triple-Drop / UAF on Ordinary `for` Loops)**
- **Status**: Resolved (saved and cleared `in_handler_arm`, `pending_callee_drops_for_break`, `arm_drops`, and `arm_initialized_locals` when cloning `IirInstView::Closure` bodies in `UnitCloner`, restoring before cloning capture initializers)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/inline_effects.rs:2950-2975` (`UnitCloner::clone_inst` — `IirInstView::Closure` saves `return_target` and `resume_target`, but leaves `in_handler_arm = true`)
  - `compiler/fcu_iir/src/inline_effects.rs:2757-2801` (`UnitCloner::clone_inst` — `IirInstView::Return` splices enclosing `callee_drops` and `outer_drops` whenever `self.in_handler_arm` is `true`)
- **Authoritative Citations**:
  - `docs/resource-management/drop-elaboration.md` (every owned value must be dropped at most once, in its owning frame)
  - `docs/algebraic-effect-and-delimited-continuation/algebraic-effect.md` (`return` inside a closure returns from the closure only, never from the enclosing handler/function)

---

## Summary

Every `for` loop in Flurry compiles to an `inline effect emit_item` handler eliminated by `compiler/fcu_iir/src/inline_effects.rs`. When `UnitCloner::clone_inst` clones a handler arm (with `self.in_handler_arm == true`) and encounters a nested **`IirInstView::Closure`** (`inline_effects.rs:2950-2975`):

```rust
IirInstView::Closure { body, params, captures, is_oneshot } => {
    // Inside a closure, Return/Resume belong to the closure, NOT the outer inlined fn!
    let saved_ret = self.return_target.take();
    let saved_res = self.resume_target.take();
    let new_body = self.clone_inst(body);
    self.return_target = saved_ret;
    self.resume_target = saved_res;
    ...
}
```

It saves and clears `return_target` and `resume_target`, **but forgets to save and clear `self.in_handler_arm` (and `pending_callee_drops_for_break`)**!

Consequently, when ANY closure written inside a **`for` loop** or `inline effect` handler arm contains an explicit **`return`**, `UnitCloner` hits lines 2757–2801:
```rust
if self.in_handler_arm && (!self.callee_drops.is_empty() || !self.outer_drops.is_empty()) {
    ...
    self.push_dst_drops_lifo(self.callee_drops, &mut stmts);
    self.push_dst_drops_lifo(self.outer_drops, &mut stmts);
    let ret = push_inst_view(self.dst, IirInstView::Return(ret_val), ...);
```
and **splices `DropCall` instructions for the enclosing function's live locals (`Vec`, `Box`, `String`, `Drop` structs) directly into the closure's own body before the closure's `Return`**!

This produces two catastrophic, 100%-safe runtime failures:
1. **Ordinary `for x in items` loop with a live `Vec<u64>` and a closure containing `return`** (`w72_3e`): **LIVE `SIGSEGV` (`O0_RC=139`) and O0-vs-O2 divergence (`O0_RC=139 | O2_RC=0`)** because the closure executes `Vec.drop` on an uncaptured outer local slot!
2. **Custom `Drop` structs (`DropCounter`) in an `inline effect` handler arm with a closure containing `return`** (`w72_3c`): **6 `Drop.drop()` calls for 2 objects (`R3C0_RC=16 | R3C2_RC=16`) at BOTH `-O0` and `-O2`** — every call to the closure re-drops both the producer's and the enclosing function's live `Drop` locals!

---

## Minimal Self-Contained Repros

### Repro 1: 100%-Ordinary `for` Loop + Closure `return` -> Live `SIGSEGV` (`w72_3e_for_loop_closure_uaf.fl`)
```flurry
use std.collections.Vec;

fn probe_for_uaf() -> u64 {
    var v = Vec<u64>.new();
    var i: u64 = 0u64;
    while i < 8u64 {
        v.push(42u64);
        i = i + 1u64;
    }

    var observed: u64 = 0u64;
    let items: Array<i32, 2> = [1, 2];
    for x in items {
        let f = |n: i32| -> i32 {
            if n > 0 {
                return n + 1;
            }
            0
        };
        let _ = f(x);
        observed = v.get_ref(0usize) match {
            p? => p.*,
            null => 88u64,
        };
        break;
    }
    observed
}

pub fn main() -> i32 {
    let r = probe_for_uaf();
    if r == 42u64 { 0 } else { r.as(i32) }
}
```

### Repro 2: Live Triple-Drop at Both `-O0` and `-O2` (`w72_3c_inline_eff_closure_in_arm.fl`)
```flurry
use std.sync.atomics.{AtomicOrdering, AtomicU64, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

inline effect yield_val(v: i32) -> void;

struct DropCounter { id: i32 }
impl Drop for DropCounter {
    fn drop(*self) {
        let _ = DROPS.fetch_add(1u64, AtomicOrdering.seq_cst);
    }
}

inline fn producer() -> #yield_val void {
    let _c = DropCounter { id: 2 };
    yield_val(10)#;
}

fn run_with_closure_return() -> i32 {
    let _outer = DropCounter { id: 1 };
    var acc: i32 = 0;
    producer()# {
        yield_val(v) => {
            let f = |x: i32| -> i32 {
                if x > 0 { return x + 1; }
                0
            };
            acc = acc + f(v) + f(v);
            resume ()
        },
    };
    acc
}

pub fn main() -> i32 {
    let r = run_with_closure_return();
    let d = DROPS.load(AtomicOrdering.seq_cst);
    -- Expected: r == 22, d == 2 -> exit 0.
    if r == 22 and d == 2u64 { 0 } else { d.as(i32) + 10 }
}
```

---

## Exact Expected vs Actual Output

- **Repro 1 (`w72_3e_for_loop_closure_uaf.fl`)**:
  - **Expected**: `CHECK_RC=0`, `B0_RC=0`, `R0_RC=0`, `B2_RC=0`, `R2_RC=0`.
  - **Actual**: `CHECK_RC=0`, `B0_RC=0`, **`R0_RC=139` (Segmentation fault)**, `B2_RC=0`, **`R2_RC=0`** (O0 crash + O0/O2 divergence!).
- **Repro 2 (`w72_3c_inline_eff_closure_in_arm.fl`)**:
  - **Expected**: `CHECK_RC=0`, `R0_RC=0` (`d == 2`), `R2_RC=0` (`d == 2`).
  - **Actual**: `CHECK_RC=0`, **`R0_RC=16` (`d == 6` drops for 2 objects!)**, **`R2_RC=16` (`d == 6` drops for 2 objects!)**.

---

## Formal Z3 SMT Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w72_wave12/verify_w72_soundness.py`:
- `[0228 Closure Return in Handler Arm] SAT`: `spec_drops=2 vs impl_drops=6 (triple-drop / live UAF & SIGSEGV!)`.

---

## Root Cause Analysis

`UnitCloner::clone_inst` at `compiler/fcu_iir/src/inline_effects.rs:2950-2975` saves and clears `self.return_target` and `self.resume_target` when cloning a `Closure`'s `body`, because `return` / `resume` / `break` / `continue` inside a closure belong solely to that closure. However, it forgets to save and reset `self.in_handler_arm = false` and `self.pending_callee_drops_for_break = false` (and `self.arm_drops`). As a result, `IirInstView::Return` inside the closure triggers the handler-arm non-local return branch at lines 2757–2801 and injects `callee_drops` and `outer_drops` from the enclosing function straight into the closure!

---

## Recommended Fix

1. In `compiler/fcu_iir/src/inline_effects.rs:2950-2975`, save and reset `self.in_handler_arm = false`, `self.pending_callee_drops_for_break = false`, and `std::mem::take(&mut self.arm_drops)` while cloning `body` of `IirInstView::Closure`, then restore them before cloning `captures` (note: capture initializers execute in the outer handler arm, NOT inside the closure body!).
2. Add regression tests for closures with explicit `return` inside both `for` loops (owning `Vec`/`Box`) and explicit `inline effect` handler arms at both `-O0` and `-O2`, asserting exact drop counts and no crashes.
