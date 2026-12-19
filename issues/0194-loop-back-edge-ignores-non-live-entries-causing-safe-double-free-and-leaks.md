# Issue 0194: `ExprView::Loop` / `verify_loop_back_edge` Ignores Non-`Live` Entry States (`PartialMoved`, `Moved`, `MaybeMoved`), Causing 5-Line 100%-Safe Double-Free, `Mutex` Deadlock, and `Linear` Discard

- **Severity**: Sev-0 (Critical Memory-Safety & Resource Soundness: 5 lines of 100%-safe Flurry cause heap use-after-free & N-fold double-free on `PartialMoved` structs in loops, silent leaks / permanent `std.sync.Mutex` lock leaks, and silent discarding of `Linear` obligations on `Moved` locals re-initialized in loops!)
- **Status**: Resolved on branch `swarm/fix-verify` (`verify_loop_back_edge` enforces `E7406` on `PartialMoved` entries and `ExprView::Loop` runs a probe pass to widen reinitialized `Moved`/`Uninitialized`/`PartialMoved` locals at the loop header with drop flags and `E7409` checks).
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/affine_cleanup.rs:1604-1661` (`ExprView::Loop`: single-pass non-fixed-point loop analysis; top-of-loop `while` `Break` snapshots iteration-0 entry state before body runs!)
  - `compiler/fcu_verify/src/affine_cleanup.rs:4502-4558` (`verify_loop_back_edge`: line 4514 ONLY checks `if matches!(entry.state, InitState::Live)`, completely ignoring `PartialMoved`, `Moved`, and `MaybeMoved`!)

## Authoritative Specification Citations
- `docs/resource-management/once-clone-copy.md:24-26, 95-109`:
  > 对于非 Copy 值，初始化另一个按值绑定、按值传参和返回，均转移该值及其可转移责任，并且源位置成为已移出状态。读取已移出的值、再次移出或再次销毁同一责任均非法。
  > `Linear` 必须恰好显式消费一次。
- `docs/resource-management/moves-and-initialization.md:29-33, 56`:
  > 完整初始化、部分初始化与已移出须分别处理... 覆盖仍持有的值时，须先兑现其旧责任。
- `docs/resource-management/drop-elaboration.md:22`:
  > 退出词法作用域时，程序按局部绑定的声明逆序清理仍持有的值。

## Minimal Self-Contained Repros

### Repro 1: 5-Line 100%-Safe Heap UAF & N-Fold Double-Free via `PartialMoved` Loop (`w58_2e_partial_moved_loop_double_free.fl`)
```flurry
use std.prelude.*;
use std.mem.Box;

static DROPS: i32 = 0;
struct Track { id: i32 }
impl Drop for Track { fn drop(*self) { DROPS = DROPS + 1; } }

struct TrackPair { a: Track, b: Track }
struct BoxPair { a: Box<i32>, b: Box<i32> }

-- Vector 1: `s` is `PartialMoved` at loop entry (`let _a = s.a;`).
-- Moving `s.b` inside a 3-iteration loop moves & drops the SAME `s.b` 3 TIMES (`DROPS == 4` instead of rejected)!
fn test_partial_moved_loop_triple_drop() -> i32 {
    DROPS = 0;
    do {
        let s = TrackPair { a: Track { id: 1 }, b: Track { id: 2 } };
        let _a = s.a; -- `s` is now `InitState::PartialMoved`!
        var i: i32 = 0;
        while i < 3 {
            let _b = s.b; -- MOVED & DROPPED ON EVERY ITERATION!
            i = i + 1;
        }
    };
    DROPS
}

-- Vector 2: 100%-SAFE Heap UAF + Double-Free on `Box<i32>`!
fn test_partial_moved_loop_box_double_free() -> i32 {
    let s = BoxPair { a: Box<i32>.new(1), b: Box<i32>.new(12345) };
    let _a = s.a; -- `s` is now `InitState::PartialMoved`!
    var sum: i32 = 0;
    var i: i32 = 0;
    while i < 2 {
        let bx = s.b; -- Iter 0 frees Box(12345); Iter 1 reads FREED Box(12345) AND FREES IT AGAIN!
        sum = sum + bx.get();
        let _p1 = Box<i32>.new(99999);
        let _p2 = Box<i32>.new(88888);
        i = i + 1;
    }
    sum
}

fn main() -> i32 {
    let d = test_partial_moved_loop_triple_drop();
    let v = test_partial_moved_loop_box_double_free();
    var hits: i32 = 0;
    if d != 2 { hits = hits + 1; }
    if v != 24690 { hits = hits + 2; }
    if hits > 0 { return hits; }
    42
}
```

### Repro 2: Loop Re-Initialization of `Moved` Local Silently Leaks `Track`, Deadlocks `std.sync.Mutex`, and Discards `Linear` Tokens (`w58_2d_loop_reinit_leak_mutex_linear.fl`)
```flurry
use std.prelude.*;
use std.sync.Mutex;

static DROPS: i32 = 0;
struct Track { id: i32 }
impl Drop for Track { fn drop(*self) { DROPS = DROPS + 1; } }

struct LinToken { id: i32 }
impl Linear for LinToken {}
fn consume_lin(t: LinToken) -> i32 { let { id } = t; id }

-- Vector 1: All 5 loop-assigned Tracks leak (`DROPS == 1` instead of `6`)!
fn test_track_loop_reinit_leak() -> i32 {
    DROPS = 0;
    do {
        var x = Track { id: 0 };
        let _m = x;
        var i: i32 = 0;
        while i < 6 {
            if i >= 1 { x = Track { id: i }; }
            i = i + 1;
        }
    };
    DROPS
}

-- Vector 2: Permanent `std.sync.Mutex` lock leak!
fn test_mutex_loop_reinit_deadlock() -> i32 {
    let m = Mutex<i32>.new(10);
    do {
        var g = m.lock();
        do { let _drop_first = g; };
        var i: i32 = 0;
        while i < 2 {
            if i == 1 { g = m.lock(); }
            i = i + 1;
        }
    };
    m.try_lock() match {
        error _ => 1,
        _! => 0,
    }
}

-- Vector 3: Two `Linear` tokens silently overwritten & discarded (`CHECK=0`)!
fn test_linear_loop_reinit_discard() -> i32 {
    var tok = LinToken { id: 0 };
    let _ = consume_lin(tok);
    var i: i32 = 0;
    while i < 3 {
        if i >= 1 { tok = LinToken { id: i }; }
        i = i + 1;
    }
    0
}

fn main() -> i32 {
    let r1 = test_track_loop_reinit_leak();
    let r2 = test_mutex_loop_reinit_deadlock();
    let r3 = test_linear_loop_reinit_discard();
    var hits: i32 = 0;
    if r1 != 6 { hits = hits + 1; }
    if r2 == 1 { hits = hits + 2; }
    if r3 == 0 { hits = hits + 4; }
    if hits > 0 { return hits; }
    42
}
```

## Expected vs Actual Output
- **Repro 1 (`w58_2e_partial_moved_loop_double_free.fl`)**:
  - **Expected**: `luna check` MUST reject moving `s.b` inside the loop with `E7406` (`LOOP_MOVE_VIOLATION`).
  - **Actual (`luna-s1-wave17` @ `caae69a5`)**: **`CHECK=0 | BUILD0=0 | BUILD2=0 | O0=3 | O2=3`** (triple-drop `DROPS == 4` + heap UAF reading poisoned memory + double-free!).
- **Repro 2 (`w58_2d_loop_reinit_leak_mutex_linear.fl`)**:
  - **Expected**: `test_linear_loop_reinit_discard` MUST fail `luna check` (`E7409`); `test_track_loop_reinit_leak` MUST emit `ConditionalOverwriteDrop` & `ConditionalScopeExitDrop` (`DROPS == 6`); `test_mutex_loop_reinit_deadlock` MUST drop `g` so `m.try_lock()` succeeds (`r2 == 0`).
  - **Actual (`luna-s1-wave17` @ `caae69a5`)**: **`CHECK=0 | BUILD0=0 | BUILD2=0 | O0=7 | O2=7`** (`DROPS == 1`, `Mutex` permanently locked, `Linear` tokens silently discarded!). IIR confirms zero `overwrite-drop %0` and zero `scope-exit-drop %0` are emitted even though drop flag `%4` is toggled!

## Formal Verification (Z3)
`tmp/formals/deep-audit/round-84a05d05/w58/verify_w58_soundness.py`:
- `[0194] Z3 SAT (PartialMoved loop double-free): [iters = 2, back_state = 2, entry_state = 1]`
- `[0194] Z3 SAT (Moved loop re-init leaks all loop vals & Linear): [iters = 5, back_state = 3, entry_state = 2]`

## Root Cause Analysis
1. **`compiler/fcu_verify/src/affine_cleanup.rs:4514` (`verify_loop_back_edge`)**:
   ```rust
   if matches!(entry.state, InitState::Live) {
       match &back.state { ... }
   }
   ```
   `verify_loop_back_edge` ONLY inspects locals whose loop-entry state is `InitState::Live`!
   - When `entry.state` is `InitState::PartialMoved { moved_fields, .. }`, moving ANY remaining unmoved field (`s.b`) inside the loop leaves `back.state` with additional moved fields (or `InitState::Moved`) — and `verify_loop_back_edge` skips it completely, allowing N-fold moves and double-frees!
   - When `entry.state` is `InitState::MaybeMoved`, moving inside the loop is likewise skipped!
2. **`compiler/fcu_verify/src/affine_cleanup.rs:1604-1661` (`ExprView::Loop`)**:
   `ExprView::Loop` evaluates the loop body **only once** starting from the pre-loop `entry_locals` instead of computing the loop-header fixed point (`header_state = entry ⊔ back_edge ⊔ continues`)!
   - When `entry.state` is `InitState::Moved` and the loop body conditionally re-initializes `x = Track { id: i }`:
     - The top-of-loop `while` exit (`if !cond { break }`) runs BEFORE `x = ...`, so `frame.break_states[0]` records `x = Moved`, making the post-loop state `Moved` (omitting `ConditionalScopeExitDrop` and skipping `Linear` exit check!).
     - Inside the loop body, `x = Track { id: i }` is only checked with `x = Moved` (never seeing `x = MaybeMoved` from iteration 1 -> 2), so `ConditionalOverwriteDrop` (and `Linear` overwrite error `E7409`) is NEVER emitted!

## Recommended Fix
1. In `compiler/fcu_verify/src/affine_cleanup.rs::verify_loop_back_edge`:
   - Check ALL entry states, not just `InitState::Live`:
     - `InitState::PartialMoved { moved_fields: entry_moved, .. }`: reject (`E7406`) if `back.state` is `Moved`, `MaybeMoved`, or `PartialMoved` with any field newly moved (`!entry_moved.contains(f)`).
     - `InitState::MaybeMoved`: reject (`E7406`) if `back.state` moves the local without re-initializing.
2. In `compiler/fcu_verify/src/affine_cleanup.rs::ExprView::Loop`:
   - Compute a **fixed-point loop-header state** (at most 2 passes over the body when any non-Copy local transitions `Moved/Uninitialized -> Live/MaybeMoved/PartialMoved` or `PartialMoved` gains newly re-initialized fields along a back-edge/continue!):
     - On pass 1, discover the joined back-edge/continue state `header' = join(entry, back, continues)`.
     - If `header' != entry` (e.g., `x` became `MaybeMoved` because the loop can initialize it on iteration `k` and re-enter on iteration `k+1`), rollback cleanup sites/diagnostics emitted during pass 1 and re-run the loop body ONCE from `header'` so that:
       - Top-of-loop `while` `Break` sees `x = MaybeMoved` (emitting `ConditionalScopeExitDrop` at scope exit & rejecting unconsumed `Linear`!).
       - `x = new_val` inside the loop sees `x = MaybeMoved` (emitting `ConditionalOverwriteDrop` for `Drop` types & rejecting overwriting `Linear` with `E7409`!).
   - (Alternatively, if re-initializing a `Moved` `Linear` local in a loop is forbidden without consuming in the same iteration, `header' = MaybeMoved` + `E7409` on overwrite/exit rejects it cleanly and soundly!)
