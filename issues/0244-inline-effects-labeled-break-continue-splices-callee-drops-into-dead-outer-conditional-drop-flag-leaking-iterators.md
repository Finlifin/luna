# Issue 0244 · `inline_effects` splices live callee drops inside dead outer `if %drop_flag` on labeled `break`/`continue`, silently leaking `VecIter`/`VecDequeIter`/`HashMapIter` and all remaining elements on every `for` loop early exit

- **Severity**: **Sev-0** (Silent `Drop` skipping & heap memory leak on EVERY labeled `break outer` and `continue outer` inside `for item in collection` over `Vec`, `VecDeque`, `HashMap`, or any consuming `Iterator` / inlined direct-passing effect handler)
- **Status**: Resolved (fixed in `2844f1d1` by splicing `callee_drops` at top-level `CleanupScope.drops` boundary via `is_outer_drop_inst`; regression-tested at O0/O2 in `fcu_inline_effects_soundness_e2e`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/inline_effects.rs:2557-2604` (`UnitCloner::clone_inst` for `IirInstView::Block` ending in outer `Break`/`Continue`)
  - `compiler/fcu_iir/src/inline_effects.rs:3174-3204` (`UnitCloner::clone_inst` for `IirInstView::DropCall` checking `self.pending_callee_drops_for_break`)

## Authoritative `docs/` Citations

- `docs/resource-management/drop-elaboration.md` & `docs/control-flow/loops.md` & `docs/algebraic-effect-and-delimited-continuation/effect-abi.md`: Early exits (`break label`, `continue label`, `return`) from an inlined direct-passing effect handler (including `for item in collection`, which desugars to a direct-passing `yield` handler over `Iterator.iterate(self)`) MUST deterministically destroy all active handler-arm locals, all active callee-owned locals (including the iterator holding unvisited elements and backing heap storage), and all enclosing loop-body locals in strict LIFO order.

## Root Cause Analysis

When `for item in v` is lowered, the compiler creates an outer iterator temporary `%5: VecIter<T>` guarded by a dynamic drop flag `%9: bool` (initialized to `true`). When `%5` is moved by value into the inlined `VecIter.iterate(self)` call, `%9` is immediately cleared to `false`, while the inlined callee takes ownership in local `%12: VecIter<T>` (whose unconditional `CleanupScope` drop is recorded in `self.callee_drops`):

```scheme
(let %5 (call-direct #3 %3))                                    ; set %9 = true
(let %11 (cleanup-scope %5 (drops (assign %9 (lit-bool false))))) ; move %5 -> %11, clears %9 = false!
(cleanup-scope
  (block (let %12 %11) ... (match %17 ...))
  (drops (drop-call scope-exit-drop %12 VecIter (glue #1))))    ; <-- unconditionally live callee_drops!
```

When cloning a handler-arm `IirInstView::Block` ending in an outer `Break(lbl)` or `Continue(lbl)` (`inline_effects.rs:2563-2598`), `UnitCloner` sets `self.pending_callee_drops_for_break = true` and recursively clones `stmts`, intending to splice `self.callee_drops` right before the first outer `DropCall` (`inline_effects.rs:3180-3204`):

```rust
IirInstView::DropCall { local, action, drop_ty, drop_glue_idx } => {
    if self.pending_callee_drops_for_break && !self.local_remap.contains_key(&local) {
        self.pending_callee_drops_for_break = false;
        let mut stmts: SmallVec<[IirId; 8]> = SmallVec::new();
        self.push_dst_drops_lifo(self.callee_drops, &mut stmts);
        ...
```

**Fatal defect**: Because `UnitCloner` descends recursively into `IirInstView::If` while `self.pending_callee_drops_for_break == true`, the first outer `DropCall` it encounters is **inside the `then` branch of `(if %9 (drop-call conditional-drop %5 VecIter) (unit))`**! `inline_effects.rs:3180` therefore splices the **unconditionally live** `callee_drops` (`drop %12`) **INSIDE the dead `(if %9 ...)` branch**, producing the following broken IIR (verified verbatim via `luna dump --emit iir`):

```scheme
(cleanup-scope (unit)
  (drops
    (drop-call scope-exit-drop %19 Track (glue #0))
    (if %9
      (block
        (drop-call scope-exit-drop %12 VecIter (glue #1))       ; <-- DEAD CODE! %9 is ALWAYS false!
        (drop-call conditional-drop %5 VecIter (glue #1)))
      (unit))
    (if %8
      (drop-call conditional-drop %2 Vec (glue #2))
      (unit))))
(break %1)
```

Because `%9` was unconditionally cleared to `false` before entering `VecIter.iterate`, `(if %9 ...)` is **never taken**! Consequently, **`drop %12` is dead code**:
- `VecIter` / `VecDequeIter` / `HashMapIter` is NEVER dropped;
- Every remaining unvisited element in the collection NEVER runs `Drop.drop`;
- The entire backing heap allocation of `Vec` / `VecDeque` / `HashMap` is permanently leaked on every `break outer` and `continue outer`!

*(Completely distinct from `issues/0166`, which concerned non-local `break`/`continue` in outlined effect handler thunks acting as silent no-ops; here `break outer` and `continue outer` execute the jump correctly in an inlined handler, but `inline_effects.rs:3180` traps `callee_drops` inside a dead outer conditional drop flag.)*

## Minimal Self-Contained Repros

### Repro 1 — Labeled `break outer` & `continue outer` Leak `VecIter` + Remaining Elements (`O0=3 | O2=3`, expected `0`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w76_wave16/w76_8c_for_early_exit_variants.fl`:

```flurry
use std.collections.Vec;
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPPED_SUM: AtomicU64 = static_atomic_u64(0);

struct Track {
    id: u64,
}

impl Drop for Track {
    fn drop(*self) {
        let cur = DROPPED_SUM.load(AtomicOrdering.relaxed);
        DROPPED_SUM.store(cur + self.id.*, AtomicOrdering.relaxed);
    }
}

fn test_labeled_break_vec() -> u64 {
    DROPPED_SUM.store(0, AtomicOrdering.relaxed);
    var i: i32 = 0;
    while:outer i < 1 {
        i = i + 1;
        var v = Vec<Track>.new();
        v.push(Track { id: 10 });
        v.push(Track { id: 20 });
        v.push(Track { id: 40 });
        for item in v {
            if item.id == 10 {
                break outer;
            }
        }
    }
    return DROPPED_SUM.load(AtomicOrdering.relaxed);
}

fn test_labeled_continue_vec() -> u64 {
    DROPPED_SUM.store(0, AtomicOrdering.relaxed);
    var i: i32 = 0;
    while:outer i < 2 {
        i = i + 1;
        var v = Vec<Track>.new();
        v.push(Track { id: 10 });
        v.push(Track { id: 20 });
        for item in v {
            if item.id == 10 {
                continue outer;
            }
        }
    }
    return DROPPED_SUM.load(AtomicOrdering.relaxed);
}

fn main() -> i32 {
    let r_brk = test_labeled_break_vec();    -- expected 70, actual 10 (leaks 20+40 & Vec buffer!)
    let r_cont = test_labeled_continue_vec(); -- expected 60, actual 20 (leaks 20 twice & 2 Vec buffers!)
    var code: i32 = 0;
    if r_brk != 70 { code = code + 1; }
    if r_cont != 60 { code = code + 2; }
    return code;
}
```

### Repro 2 — Same Leak Across `VecDeque<Track>` and `HashMap<u64, Track>` (`O0=3 | O2=3`, expected `0`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w76_wave16/w76_8g_for_deque_map_and_custom_dp.fl`:
- `for item in d` (`VecDeque<Track>`) with `break outer;` leaks remaining elements & ring buffer (bit 0 = 1).
- `for entry in m` (`HashMap<u64, Track>`) with `break outer;` leaks remaining entries & hash table buffer (bit 1 = 2).

## Exact Expected vs Actual Output

| Repro | `check` | Expected | Actual `-O0` | Actual `-O2` |
|---|---:|---:|---:|---:|
| `w76_8c_for_early_exit_variants.fl` | `0` | `0` (`r_brk=70, r_cont=60`) | **`3`** (`r_brk=10, r_cont=20`, both leaked!) | **`3`** |
| `w76_8g_for_deque_map_and_custom_dp.fl` | `0` | `0` (`r_d=30, r_m=30`) | **`3`** (`VecDeque` & `HashMap` both leaked!) | **`3`** |

## Formal Z3 Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w76_wave16/verify_w76_soundness.py`:
- Moving the outer iterator `%5` into callee `self` sets `outer_drop_flag = False` and `callee_live = True`. Splicing `callee_drops` inside `if outer_drop_flag` yields `callee_live && !callee_dropped` (**SAT** leak counterexample).
- Splicing `callee_drops` unconditionally at the top-level statement / `CleanupScope.drops` list boundary right before the first outer drop statement (outside any conditional `If`) makes `callee_live && !callee_dropped` **UNSAT**.

## Recommended Fix

In `compiler/fcu_iir/src/inline_effects.rs`:
1. Do **NOT** splice `self.callee_drops` inside a nested `IirInstView::DropCall` (which may be nested inside an `IirInstView::If` drop-flag guard!).
2. Instead, splice `self.callee_drops` at the **unconditional top-level drop list** of the `CleanupScope` / `Block` preceding the outer `Break`/`Continue` — specifically right before the first top-level drop statement that drops an outer (non-`local_remap`) local (whether that top-level statement is a direct `DropCall` or an `If { then_br: DropCall, ... }`), so `callee_drops` executes **unconditionally** in LIFO order between arm-local drops and outer-scope drops.
3. Add end-to-end tests covering labeled `break` and `continue` out of `for` loops over `Vec`, `VecDeque`, and `HashMap` (verifying every element's `Drop` runs and no buffers leak).
