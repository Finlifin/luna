# Issue 0265: `memory_effects` Loop Analysis Drops Buffer Kills and Enum Layout Invalidations on `break` and `continue` Paths

- **Severity**: Sev-0 (Missing `E7302` / `E7303` memory-view invalidation checks across loop `break` / `continue` paths, resulting in dereference of invalidated enum payloads and freed `Vec` buffers at `-O0` and `-O2`)
- **Status**: Resolved on `swarm/fix-verify` (`fcu_verify/src/memory_effects.rs`: `MemLoopFrame` `loop_stack` collects `break_states` and `continue_states` across `Loop`/`Break`/`Continue`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:3957-4025` (`ExprView::Loop`, `ExprView::Break`, and `ExprView::Continue` omit `loop_stack` / `break_states` / `continue_states`)

## Authoritative Specification
- `docs/resource-management/memory-effects.md` & `docs/resource-management/pointers.md`:
  - Any buffer reallocation/clear (`kill(self.buffer())`) or enum tag mutation (`invalidate_layout`) that executes before `break` must remain visible after the loop exits; any mutation/kill that executes before `continue` must remain visible on subsequent loop iterations (`E7302` / `E7303`).

## Minimal Self-Contained Repro (`w82_2_loop_break_continue_erases_kills_uaf.fl`)
```flurry
use std.collections.Vec;

enum TagPtr {
    ptr(*u64),
    num(usize),
}

fn break_hides_enum_invalidation(cond: bool) -> u64 {
    var x: u64 = 42u64;
    var e = TagPtr.ptr(x.ref);
    e.ref match {
        TagPtr.ptr(q) => {
            while true {
                if cond {
                    e = TagPtr.num(1usize);
                    break;
                }
                break;
            }
            -- `e` was overwritten before `break`, yet E7303 is never emitted!
            return q.*.*;
        },
        TagPtr.num(_) => return 0u64,
    }
}

fn continue_hides_vec_clear() -> u64 {
    var v = Vec<u64>.new();
    v.push(11u64);
    v.push(22u64);
    let p? = v.get_ref(0usize) else { return 0u64; };
    var i: u64 = 0u64;
    while i < 2u64 {
        i = i + 1u64;
        if i == 1u64 {
            v.clear();
            v.shrink_to_fit();
            var other = Vec<u64>.new();
            other.push(99u64);
            other.push(99u64);
            continue;
        }
        -- `v` was cleared & shrunk on iteration 1 before `continue`, yet E7302 is never emitted!
        return p.*;
    }
    return 0u64;
}

fn main() -> i32 {
    let u = continue_hides_vec_clear();
    let s = break_hides_enum_invalidation(true);
    return (u +% s).as(i32);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Expected**: `luna check` must reject `break_hides_enum_invalidation` with `E7303` (invalidated enum layout view `q`) and reject `continue_hides_vec_clear` with `E7302` (invalidated `Vec` view `p`).
- **Actual**: `luna check` exits `0` with zero diagnostics; compiled binary exits **`O0=139 | O2=139`** (dereferencing `1usize` as `*u64` after reading freed `Vec` storage).

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w82_wave22/verify_w82_soundness.py::verify_0265_memory_effects_loop_break_continue`:
- Counterexample: `[branch_kills_view = True, branch_ends_with_break_or_continue = True]` -> `branch_marked_diverged` suppresses propagation of the kill to both post-loop and back-edge states.

## Root Cause Analysis
Unlike `affine_cleanup.rs:1604-1695` and `flow_behavior.rs:2460-2496` (both of which maintain a `loop_stack` collecting `break_states`/`continue_states` by loop label), `compiler/fcu_verify/src/memory_effects.rs:3957-4025` has **no `loop_stack`**:
```rust
ExprView::Break(_) | ExprView::Continue(_) => {
    self.check_scheduled_drops_at_expr(state, expr);
    state.diverged = true;
    DepSet::new()
}
```
When `break` or `continue` appears inside an `if` / `match` arm, setting `state.diverged = true` causes `ExprView::If` (`line 3794`) and `ExprView::Match` (`line 3926`) to **discard** that branch's `MemoryState` completely instead of recording it for the target `ExprView::Loop`. Consequently:
1. All `generation` / `interior_generation` / `layout_epoch` bumps and `local_deps` updates prior to `break` never reach the post-loop state.
2. All `generation` / `interior_generation` / `layout_epoch` bumps prior to `continue` never reach the loop fixpoint back-edge (`loop_state.join_from(...)`).
3. Inner scopes bypassed by labeled `break`/`continue` also miss `exit_top_scope_with_dropck`.

## Recommended Fix
Mirror `affine_cleanup.rs` and `flow_behavior.rs` in `compiler/fcu_verify/src/memory_effects.rs`:
1. Maintain a `loop_stack` keyed by loop `identity: LocalIdx`, storing `entry_scope_depth`, `break_states: Vec<MemoryState>`, and `continue_states: Vec<MemoryState>`.
2. On `ExprView::Break(label)` and `ExprView::Continue(label)`, unwind scopes down to the target loop's `entry_scope_depth` via `exit_top_scope_with_dropck`, push the resulting `MemoryState` into the target frame's `break_states` or `continue_states`, and then mark `state.diverged = true`.
3. In `ExprView::Loop`, join all `continue_states` (plus normal fallthrough if `!iter_state.diverged`) into `loop_state` on every fixpoint round, and join all `break_states` into the post-loop `state` (marking `state.diverged = true` if `break_states.is_empty()`).
