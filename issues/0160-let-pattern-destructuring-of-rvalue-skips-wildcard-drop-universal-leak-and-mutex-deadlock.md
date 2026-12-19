# Issue 0160: `let` Destructuring of Any Rvalue With Wildcard Sub-Patterns (`let (_, x2) = rvalue;`, `let Pair { a: _, b } = rvalue;`) Silently Never Drops `_` — Universal Resource Leak & Permanent `Mutex` Deadlock (`O0/O2=99`)

- **Severity**: **Sev-0** (Universal silent drop elision on everyday idiomatic Flurry `let` destructuring — permanently deadlocks `Mutex`, leaks `Box`/`Vec`/`String`/`File` and multi-allocator allocations, and skips custom `Drop` destructors!)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` (reproduced on `sound/fixes@80d2b68e` / `luna-s1-w11`, `--sysroot library-s1-w11`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/lower.rs:4890-4997` (`ExprView::LetPattern` never calls `self.register_pat_wild_drop_glues(pattern, v_ty, false)` for aggregate patterns with wildcard sub-patterns!)
  - `compiler/fcu_iir/src/llvm_emit.rs:4936-4988` (`IirInstView::LetPattern` never calls `self.emit_wild_drop_cleanups(...)` on rvalue scrutinees, unlike `IirInstView::Match`!)

---

## Authoritative Semantics

- **`docs/resource-management/drop-elaboration.md`**:
  - Any non-`Copy` droppable sub-value discarded by a wildcard sub-pattern `_` inside a `let` destructuring of an rvalue temporary (e.g., `let (_, tag) = (m.lock(), 1);`, `let (_, x2) = make_pair();`, `let Pair { a: _, b } = make_pair();`, `let (_, x2) = make_pair<a1, a2>() match { ... };`, or refutable `let (_, x2)? = opt else { ... };`) MUST have its `Drop` destructor executed (with its exact runtime allocator environment for runtime-dependent types), matching `match` rvalue destructuring (`(Tracked { 1 }, Tracked { 2 }) match { (_, x2) => ... }`) and local-variable destructuring (`let pair = ...; let (_, x2) = pair;`).

---

## Minimal Self-Contained Repros

### Repro A: 6-Line Permanent `Mutex` Deadlock (`O0=99 | O2=99`, Expected `42`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w38/so0159f_wild_mutex_guard_deadlock.fl`:

```flurry
use std.sync.{Mutex, MutexGuard};

fn main() -> i32 {
    var m = Mutex<i32>.new(42);
    if true {
        let (_, tag) = (m.lock(), 1);
        let _ = tag;
        -- The discarded `MutexGuard<i32>` in `_` is NEVER dropped!
    }
    -- `try_lock()` fails with `WouldBlock` (99) — `m` is permanently deadlocked!
    m.try_lock() match {
        g2! => g2.as_ptr().*,
        error _ => 99,
    }
}
```

### Repro B: Plain Rvalue Call / Tuple Literal / Struct Literal Silently Skips Wildcard `Drop` (`O0=1 | O2=1`, Expected `2`)
Saved at:
- `tmp/formals/deep-audit/round-84a05d05/w38/so0159e_wild_plain_drop_direct.fl`: `let (_, x2) = make_pair();` -> **`O0=1 | O2=1`** (expected `2`!).
- `tmp/formals/deep-audit/round-84a05d05/w38/so0159g_wild_tuple_lit_plain_drop.fl`: `let (_, x2) = (Tracked { id: 1 }, Tracked { id: 2 });` -> **`O0=1 | O2=1`** (expected `2`!).
- `tmp/formals/deep-audit/round-84a05d05/w38/so0159j_let_struct_rvalue_wild_drop.fl`: `let Pair { a: _, b } = Pair { a: Tracked { id: 1 }, b: Tracked { id: 2 } };` -> **`O0=1 | O2=1`** (expected `2`!).

### Repro C: Multi-Allocator Returned Tuple Wildcard Destructuring Leaks `Box` (Follow-Up to `0159`)
Saved at:
- `tmp/formals/deep-audit/round-84a05d05/w38/so0159a_wild_match_diag.fl`: `let (_, x2) = make_pair<a1.ref, a2.ref>() match { p! => p, error _ => return 99 };` -> **`a1=0, a2=1` (`O0=10 | O2=10`, expected `11`!)**.
- `tmp/formals/deep-audit/round-84a05d05/w38/so0159b_wild_match_second_pos.fl`: `let (x1, _) = make_pair<a1.ref, a2.ref>() match { p! => p, error _ => return 99 };` -> **`a1=1, a2=0` (`O0=1 | O2=1`, expected `11`!)**.
- `tmp/formals/deep-audit/round-84a05d05/w38/so0159c_wild_direct_call.fl`: `let (_, x2) = make_pair<a1.ref, a2.ref>();` -> **`a1=0, a2=1` (`O0=10 | O2=10`, expected `11`!)**.

(Contrast: `so0159i` `match` rvalue `(_, x2) => x2.id` drops BOTH (`2`), `so0159h` local-variable `let pair = ...; let (_, x2) = pair;` drops BOTH (`2`), and `so0159k` bare `let _ = Tracked { id: 1 };` drops (`1`)!)

---

## Expected vs Actual Output

### Expected
- Repro A (`so0159f`): `MutexGuard` in `_` drops immediately, unlocking `m` -> **`42`**.
- Repros B (`so0159e`, `so0159g`, `so0159j`): both `Tracked` values drop -> **`2`**.
- Repros C (`so0159a`, `so0159b`, `so0159c`): both `a1` and `a2` receive 1 dealloc -> **`11`**.

### Actual (on `luna-s1-w11` / `sound/fixes@80d2b68e`)
```text
so0159f_wild_mutex_guard_deadlock.fl: check=0 | O0=99 | O2=99  (PERMANENT MUTEX DEADLOCK!)
so0159e_wild_plain_drop_direct.fl:    check=0 | O0=1  | O2=1   (expected 2!)
so0159g_wild_tuple_lit_plain_drop.fl: check=0 | O0=1  | O2=1   (expected 2!)
so0159j_let_struct_rvalue_wild_drop:  check=0 | O0=1  | O2=1   (expected 2!)
so0159a_wild_match_diag.fl:           check=0 | O0=10 | O2=10  (expected 11; a1 leaked!)
so0159b_wild_match_second_pos.fl:     check=0 | O0=1  | O2=1   (expected 11; a2 leaked!)
so0159c_wild_direct_call.fl:          check=0 | O0=10 | O2=10  (expected 11; a1 leaked!)
```

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w38/verify_w38_soundness.py`:
- **SAT (unsound)**: `is_rvalue_scrut = True`, `has_wild_drop_field = True`, `emits_wild_cleanups = False` => `dropped_fields = 1 < total_fields = 2`.
- **UNSAT (soundness restored)**: calling `register_pat_wild_drop_glues` + `emit_wild_drop_cleanups` in `LetPattern` when `value` is not a local variable (or when `drop_temp_let_pat` materializes a temporary) guarantees `dropped_fields == total_fields`.

---

## Root Cause Analysis

1. In `compiler/fcu_iir/src/lower.rs:4890-4997`, `ExprView::LetPattern` handles:
   - bare top-level `PatView::Wild` (`let _ = rvalue;`) at lines `4897-4928`, and
   - whole-temporary drop on failure/non-moving success when `otherwise.is_some()` at lines `4939-4991`.
   - For **every other `LetPattern` on a non-`Local` rvalue** (and also for `otherwise.is_some()` when `pat_moves_non_copy(pattern)` is true, e.g., `let (_, x2)? = opt else { return; };`!), `lower.rs` **never calls `self.register_pat_wild_drop_glues(pattern, v_ty, false)`**!
2. In `compiler/fcu_iir/src/llvm_emit.rs:4936-4988`, `IirInstView::LetPattern` emits `self.emit_pattern_match(...)` and branches straight to `ok_bb` — it **never calls `self.emit_wild_drop_cleanups(...)`** for non-`Local` scrutinees!
3. Because `value` is an rvalue temporary (NOT a named local variable), `fcu_verify::affine_cleanup` emits NO `DropPartialField` cleanup site for `value` either (unlike `so0159h` where `pair` is a named local that receives `DropPartialField` for field 0!), so the wildcard-discarded fields are **dropped by nobody**.

---

## Recommended Fix

1. **`compiler/fcu_iir/src/lower.rs:4890-4997` (`ExprView::LetPattern`)**:
   - Whenever `!matches!(self.body.expr_view(value), ExprView::Local(_))` (including both irrefutable `let (_, x2) = rvalue;` AND refutable `let (_, x2)? = opt else { ... };` where `pat_moves_non_copy(pattern)` is true), call `self.register_pat_wild_drop_glues(pattern, v_ty, false)` so every wildcard-discarded droppable field has its exact `DropGlueRoot` (including compacted runtime allocator `env_shape` for multi-allocator tuples/records/enums!).
2. **`compiler/fcu_iir/src/llvm_emit.rs:4936-4988` (`IirInstView::LetPattern`)**:
   - Mirror `IirInstView::Match`: when the scrutinee `value` is NOT an `IirInstView::Local(_)` (or is a synthetic `LetPattern` temp that was NOT dropped as a whole on `ok_bb`), call `self.emit_wild_drop_cleanups(ctx, pattern, scrut_val, scrut_ty_tr)` right on the matched (`ok_bb`) path (after any guard succeeds, before leaving `LetPattern`)!
   - Be careful NOT to double-drop when `value` IS a user `Local` (which already gets `DropPartialField` from `fcu_verify::affine_cleanup`) or when `drop_temp_let_pat` already emitted `drop_on_ok` (`!pat_moves_non_copy(pattern)`).
3. **Regression tests**:
   - `-O0` & `-O2` tests for `so0159f` (`MutexGuard` no deadlock -> `42`), `so0159e`/`g`/`j` (`DROPS == 2`), `so0159a`/`b`/`c` (multi-allocator `a1 == 1 && a2 == 1`), plus a refutable `let (_, x2)? = make_opt_pair() else { return 1; };` test and a local-var `so0159h` control verifying no double-drop (`DROPS == 2`, NOT `3`)!
