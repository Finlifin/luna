# Issue 0280: `affine_cleanup` `ExprView::Closure` Omits Diverging-Branch Moves from `consumes_affine_capture` — Safe Triple-Drop and `Vec` Heap Double-Free

- **Severity**: Sev-0 (100%-safe multi-call use-after-move, triple-drop of `Track`, and triple-free / heap UAF of `Vec<u64>` at both `-O0` and `-O2`)
- **Status**: Resolved on `swarm/fix-verify` (`fcu_verify/src/affine_cleanup.rs`: closure capture-move frame tracks diverging-branch moves before one-shot classification)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/affine_cleanup.rs:3087-3096` (`ExprView::Closure` checks only `closure_state.locals[cidx].state` at normal fallthrough exit to decide `consumes_affine_capture`, ignoring moves on diverging `return` branches)

## Authoritative Specification
- `docs/functions/closures.md` & `docs/resource-management/ownership-and-moves.md`:
  - Any closure that moves out of a captured non-`Copy` variable on *any* reachable execution path (including a branch ending in `return`) MUST be classified as a one-shot (`Once`) closure: it may be called at most once (`E7401` on second call), and its environment slot must be marked consumed (`ConsumeClosureEnv`) so the closure's drop glue does not double-drop already-moved captures.

## Minimal Self-Contained Repros

### Repro A — Deterministic `Track` Triple-Drop (`w85_1b_closure_diverging_move_triple_drop.fl`)
```flurry
struct Track {
    log: *i32,
}
impl Drop for Track {
    fn drop(*self) {
        self.log.*.* = self.log.*.* + 10i32;
    }
}

fn consume_track(t: Track) {
    let _ = t;
}

^attrs.compilation.inline_never
fn test_triple_drop() -> i32 {
    var log: i32 = 0i32;
    do {
        let t = Track { log: log.ref };
        let f = |cond: bool| -> i32 {
            if cond {
                consume_track(t);
                return 1i32;
            }
            2i32
        };
        let _ = f(true);
        let _ = f(true);
    };
    return log;
}

fn main() -> i32 {
    return test_triple_drop();
}
```

### Repro B — Live `Vec<u64>` Heap Double/Triple-Free (`w85_1c_closure_diverging_move_vec_double_free.fl`)
```flurry
use std.collections.Vec;

fn consume_vec(v: Vec<u64>) -> u64 {
    return v.len().as(u64);
}

^attrs.compilation.inline_never
fn test_vec_double_free() -> u64 {
    var v = Vec<u64>.new();
    v.push(100u64);
    v.push(200u64);
    let f = |cond: bool| -> u64 {
        if cond {
            return consume_vec(v);
        }
        0u64
    };
    let a = f(true);
    let b = f(true);
    return a + b;
}

fn main() -> i32 {
    return test_vec_double_free().as(i32);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Expected**: `luna check` must classify `f` as a one-shot closure and reject the second call `f(true)` with `E7401` (use of moved one-shot closure); even for a single `f(true)` call, `t` / `v` must be dropped exactly once (`log == 10`), never double-freed by `f`'s closure drop glue.
- **Actual**:
  - Repro A (`w85_1b`): `check_rc=0`, **`O0=30 | O2=30`** — `Track.drop` runs **3 times** (once per `f(true)` call + once in `f`'s scope-exit closure drop glue)!
  - Repro B (`w85_1c`): `check_rc=0`, **`O0=4 | O2=4`** — `Vec<u64>`'s heap buffer is moved and freed **3 times** (double/triple free)!

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w85_wave25/verify_w85_soundness.py::verify_0280_closure_diverging_move_double_free`:
- Counterexample: `[moved_in_diverging_branch = True, moved_at_fallthrough = False, tracks_any_path_move = False]` (SAT).
- Fix soundness: `tracks_any_path_move == True` proves `double_free` UNSAT.

## Root Cause Analysis
In `compiler/fcu_verify/src/affine_cleanup.rs:3087-3096`:
```rust
let consumes_affine_capture = captures_linear
    || captures.iter().any(|cap| {
        let cidx = cap.binding.index();
        let is_copy = self.local_is_copy.get(cidx).copied().unwrap_or(false);
        !is_copy
            && closure_state
                .locals
                .get(cidx)
                .is_some_and(|t| !matches!(t.state, InitState::Live))
    });
```
When `if cond { consume_track(t); return 1i32; }` runs, `then_state` moves `t` and then diverges (`then_state.diverged = true`). `ExprView::If` joins the diverged `then_state` with the fallthrough `else_state` (where `t` is still `InitState::Live`), so after the `if`, `closure_state.locals[t].state` is still `InitState::Live`! Line 3095 therefore computes `consumes_affine_capture == false`, failing to mark `f` one-shot and failing to emit `CleanupAction::ConsumeClosureEnv` — causing `f`'s drop glue to drop `t` again even after a single call, and allowing unlimited calls `f(true); f(true); ...`!

## Recommended Fix
Track a per-closure-frame `moved_captures: SmallVec<[LocalIdx; 4]>` (or check all `return`-path exit states + any move site targeting a captured local inside the closure body, rather than only the final fallthrough `closure_state`) so `consumes_affine_capture` is `true` whenever *any* reachable path inside the closure body moves or partially moves a non-`Copy` capture.
