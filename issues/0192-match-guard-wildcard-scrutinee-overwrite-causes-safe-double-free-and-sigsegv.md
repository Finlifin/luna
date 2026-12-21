# Issue 0192: Match Guard Overwriting Scrutinee (`e = ...` or `overwrite_ptr(e.ref)`) on Wildcard Arm Causes 100%-Safe Double-Drop, Heap UAF, Double-Free, and Live `SIGSEGV`

- **Severity**: Sev-0 (Critical Memory-Safety Unsoundness: 6 lines of 100%-safe Flurry with zero `unsafe` cause double-drop, heap use-after-free, double-free, allocator free-list corruption, and live `SIGSEGV` at both `-O0` and `-O2`)
- **Status**: Resolved on branch `swarm/fix-verify` (`affine_cleanup` borrows the matched scrutinee during guard evaluation (`E7403`), and `memory_effects` protects the matched scrutinee from `Write`/`Kill`/`Move` during `match`/`let`/pattern guards (`E7303`)).
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/affine_cleanup.rs:1342-1356, 1459-1565` (`ExprView::Match`: does not borrow/pin `direct_affine_local` during match guard evaluation!)
  - `compiler/fcu_verify/src/memory_effects.rs:3847-3918` (`ExprView::Match`: does not check that `scrutinee_local` was not mutated/overwritten/invalidated by a prior arm's guard before binding subsequent arms!)
  - `compiler/fcu_iir/src/match_dag_emit.rs` (evaluates scrutinee into a pre-guard shallow bitwise snapshot while `affine_cleanup` allows guards to overwrite & drop the live local `e`!)

## Authoritative Specification Citations
- `docs/resource-management/once-clone-copy.md:24-26`:
  > 对于非 Copy 值，初始化另一个按值绑定、按值传参和返回，均转移该值及其可转移责任... 读取已移出的值、再次移出或再次销毁同一责任均非法。
- `docs/resource-management/drop-elaboration.md:22`:
  > 一个值离开清理范围时，程序会结束它仍持有的责任... 编译器跳过未初始化和已移出位置。
- Second-order bypass of Issue `0076` (match-guard mutation soundness).

## Minimal Self-Contained Repro (`w56_2g_guard_direct_and_ptr_overwrite.fl`)
```flurry
use std.prelude.*;
use std.mem.Box;

static DROPS: i32 = 0;

struct Track { id: i32 }
impl Drop for Track { fn drop(*self) { DROPS = DROPS + 1; } }

enum ETrack {
    a(Track),
    b(i32),
}

enum EBox {
    a(Box<i32>),
    b(i32),
}

fn overwrite_ptr(p: *EBox) {
    p.* = EBox.b(99);
}

-- Vector A: Direct overwrite `e = ETrack.b(99)` in wildcard guard -> DOUBLE DROP (`DROPS == 2`)!
fn test_direct_overwrite_double_drop() -> i32 {
    DROPS = 0;
    do {
        var e: ETrack = ETrack.a(Track { id: 10 });
        let _r = e match {
            ETrack.a(_) if do { e = ETrack.b(99); false } => 0,
            ETrack.a(t) => t.id + 100,
            ETrack.b(n) => n,
        };
    };
    DROPS
}

-- Vector B: Overwrite `e` via pointer `overwrite_ptr(e.ref)` in wildcard guard -> HEAP UAF + DOUBLE FREE!
fn test_ptr_overwrite_box_uaf() -> i32 {
    var e: EBox = EBox.a(Box<i32>.new(12345));
    let r = e match {
        EBox.a(_) if do { overwrite_ptr(e.ref); false } => 0,
        EBox.a(bx) => do {
            let _p1 = Box<i32>.new(99999);
            let _p2 = Box<i32>.new(88888);
            let _p3 = Box<i32>.new(77777);
            let _p4 = Box<i32>.new(66666);
            bx.get()
        },
        EBox.b(n) => n,
    };
    r
}

-- Vector C: Direct overwrite `e = EBox.b(99)` in wildcard guard -> HEAP UAF + DOUBLE FREE!
fn test_direct_overwrite_box_uaf() -> i32 {
    var e: EBox = EBox.a(Box<i32>.new(54321));
    let r = e match {
        EBox.a(_) if do { e = EBox.b(99); false } => 0,
        EBox.a(bx) => do {
            let _p1 = Box<i32>.new(99999);
            let _p2 = Box<i32>.new(88888);
            let _p3 = Box<i32>.new(77777);
            let _p4 = Box<i32>.new(66666);
            bx.get()
        },
        EBox.b(n) => n,
    };
    r
}

fn main() -> i32 {
    let d1 = test_direct_overwrite_double_drop();
    let r2 = test_ptr_overwrite_box_uaf();
    let r3 = test_direct_overwrite_box_uaf();
    var hits: i32 = 0;
    if d1 != 1 { hits = hits + 1; }
    if r2 != 12345 { hits = hits + 2; }
    if r3 != 54321 { hits = hits + 4; }
    if hits > 0 { return hits; }
    42
}
```

## Expected vs Actual Output
- **Expected**: `luna check` MUST reject mutating/overwriting/moving the matched scrutinee local `e` inside ANY match guard (`E7403` / `E7303`) — whether directly (`e = ...`) or via pointer (`overwrite_ptr(e.ref)`).
- **Actual (`luna-s1-wave17` @ `caae69a5`)**:
  - `w56_2d_guard_wildcard_overwrite_double_free.fl` (Vectors A + C): **`CHECK=0 | BUILD0=0 | BUILD2=0 | O0=3 | O2=3`** (double-drop `DROPS == 2` + `bx.get()` reads poisoned freed heap memory + double-free!).
  - `w56_2g_guard_direct_and_ptr_overwrite.fl` (Vectors A + B + C): **`CHECK=0 | BUILD0=0 | BUILD2=0 | O0=139 (SIGSEGV) | O2=139 (SIGSEGV)`** (double-free corrupts MimAllocator free-list and crashes with `SIGSEGV`!).

## Formal Verification (Z3)
`tmp/formals/deep-audit/round-84a05d05/w56/verify_w56_soundness.py`:
- `[0192] Z3 SAT (100%-safe match guard UAF + double-free): [arm2_consumes_snap = True, arm1_has_binding_used_in_body = False, guard_returns_false = True, snap_holds_ptr0 = True, guard_overwrites_e = True]`

## Root Cause Analysis
1. **Codegen (`match_dag_emit.rs`)**: `e match { ... }` loads a shallow bitwise snapshot of `e` (containing the raw pointer inside `Box<i32>`) ONCE at match entry, BEFORE testing Arm 1's guard.
2. **`compiler/fcu_verify/src/affine_cleanup.rs:1342-1356, 1459-1565`**:
   `ExprView::Match` records `direct_affine_local = Some(e)` and calls `check_local_readable(state, e, ...)` — **without placing an active borrow on `e` during guard evaluation**!
   - When Arm 1 uses a non-consuming wildcard pattern (`EBox.a(_)`), `pattern_consumes_scrutinee` is `false`, so `e` remains `InitState::Live` with `borrow_count == 0` while `arm.guard` executes!
   - Thus `e = EBox.b(99)` (and `overwrite_ptr(e.ref)`) passes `affine_cleanup` and runs an overwrite-drop freeing `e`'s `Box<i32>`!
   - When the guard returns `false`, control falls through to Arm 2 (`EBox.a(bx)`), which extracts `bx` from the **stale pre-guard bitwise snapshot** (pointing to the ALREADY-FREED `Box<i32>`), reads freed memory, and frees it a SECOND time at Arm 2 exit!
3. **`compiler/fcu_verify/src/memory_effects.rs:3847-3918`**:
   - Arm 1 (`EBox.a(_)`) introduces no `LayoutStable` binding, so `e = EBox.b(99)` does not trigger `E7303` inside Arm 1.
   - Arm 2 (`EBox.a(bx)`) binds `bx` using `fallthrough_state`'s **fresh post-guard `layout_epoch`** instead of checking against the **pre-match `layout_epoch` / `generation`** of `scrutinee_node` captured before the first guard ran!

## Recommended Fix
1. In `compiler/fcu_verify/src/affine_cleanup.rs::ExprView::Match`: while testing patterns and evaluating any match guard (`arm.guard` or embedded pattern exprs) on a `direct_affine_local` (or any scrutinee local), hold an active immutable/pin borrow on `scrut_local` (released only after the guard finishes and before the winning arm body executes!), rejecting BOTH direct overwrites/moves (`e = ...`, `consume(e)`) AND mutable pointer borrows (`e.ref` passed to a mutating call!) inside match guards (`E7403`).
2. In `compiler/fcu_verify/src/memory_effects.rs::ExprView::Match`: snapshot `pre_match_scrutinee_epoch = (node.generation, node.layout_epoch, node.interior_generation)` before the arm loop; whenever a guard mutates/overwrites/kills `scrutinee_node` (changing its `generation` or `layout_epoch`), emit `E7303` immediately (covering BOTH direct `e = ...` AND indirect pointer mutation `overwrite_ptr(e.ref)`!).
3. Add regression tests covering direct overwrite (`e = ...`), pointer overwrite (`overwrite_ptr(e.ref)`), move (`consume(e)`), and positive read-only guard inspection (`EBox.a(_) if e_flag => ...`).
