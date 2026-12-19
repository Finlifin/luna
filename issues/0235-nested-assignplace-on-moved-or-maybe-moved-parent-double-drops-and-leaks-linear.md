# Issue 0235 · Nested `AssignPlace` (`o.inner.v = ...`) on `MaybeMoved`/`Moved` parent field double-drops moved value and silently leaks new `Drop`/`Linear` value

- **Severity**: Sev-0 (Soundness Breach — 100%-safe DOUBLE-DROP / DOUBLE-FREE of already-moved value + silent leak of newly assigned `Drop` and `Linear` values)
- **Status**: Resolved on branch `swarm/fix-verify` (`ExprView::AssignPlace` rejects assigning into moved/maybe-moved/uninitialized roots and requires depth >= 2 parent fields to be unconditionally live).
- **Affected Subsystem**: `compiler/fcu_verify/src/affine_cleanup.rs:1168-1284` (`ExprView::AssignPlace`)
- **Authoritative Spec**:
  - `docs/resource-management/moves-and-initialization.md`: overwriting an already-moved/uninitialized sub-field must neither drop uninitialized/moved storage nor leak the newly stored `Drop`/`Linear` value.
  - `docs/resource-management/once-clone-copy.md`: `Linear` values must be consumed exactly once (`E7409`); affine values must be dropped at most once.

---

## Root Cause Analysis

In [`compiler/fcu_verify/src/affine_cleanup.rs:1168-1284`](../compiler/fcu_verify/src/affine_cleanup.rs#L1168-L1284), `ExprView::AssignPlace` handles nested field assignment `o.inner.v = new_val` (`place.field_count() >= 2`) with three compounding defects:

1. **Unconditional drop on `MaybeMoved` parent (`field_status == 1`, lines 1224-1229)**:
   ```rust
   let action = if field_status == 1 && place.field_count() == 1 {
       CleanupAction::DropConditional
   } else {
       CleanupAction::DropPartialField
   };
   self.emit_cleanup_site_field(expr, action, Some(fidx), root, field_ty);
   ```
   When `o.inner` was conditionally moved (`if cond { consume(o.inner); }`), `field_status == 1`, **but because `place.field_count() == 2 != 1`**, the `if` fails and falls into the `else` branch, emitting an **UNCONDITIONAL `DropPartialField`**! At runtime when `cond == true`, `o.inner.v` was ALREADY dropped by `consume(o.inner)` and is **DOUBLE-DROPPED** on the overwrite!
2. **Newly assigned value silently leaked (lines 1249-1282)**:
   ```rust
   if place.field_count() == 1 && let Some(fidx) = first_field {
       // clears moved_fields / maybe_moved_fields and emits SetDropFlag!
   }
   ```
   Because `place.field_count() == 2`, `o.inner` is NEVER marked live and its drop flag stays cleared (`0`). When `o` exits scope, the newly stored `o.inner.v` is **NEVER DROPPED**!
3. **Writing into an unconditionally `Moved` parent (`field_status == 0`, line 1199) silently accepts and leaks `Linear`/`Drop` values**:
   When `o.inner` was unconditionally moved (`take_lin(o.inner)`), `field_status == 0`: `AssignPlace` emits NO error for mutating a field of a moved struct, does NOT update `track.state`, and **silently leaks any `Linear` or `Drop` value assigned into `o.inner.v`**!

---

## Z3 Formal Proof

Script: `tmp/formals/deep-audit/round-84a05d05/w74_wave14/verify_w74_soundness.py` (`proof_0235_nested_assignplace_double_drop_and_leak`) — **SAT** for BOTH `field_status == 1` (`double_drop = True ∧ leaks_new_val = True`) and `field_status == 0` (`Linear` leaked into moved parent).

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: 100%-Safe Simultaneous Double-Drop (`+20`) AND Silent Leak (`+100` missing) (`w74_4b_assignplace_double_drop.fl`)
```flurry
struct DropTok { log: *i64, id: i64 }
impl Drop for DropTok {
    fn drop(*self) -> void { self.*.log.* = self.*.log.* + self.*.id; }
}
struct Inner { v: DropTok }
struct Outer { inner: Inner, tag: i64 }
fn consume_inner(x: Inner) -> void { let _ = x; }

fn trigger(cond: bool, log: *i64) -> void {
    var o = Outer { inner: Inner { v: DropTok { log: log, id: 10i64 } }, tag: 1i64 };
    if cond {
        consume_inner(o.inner); -- drops id=10 ONCE here
    }
    o.inner.v = DropTok { log: log, id: 100i64 }; -- DOUBLE-DROPS id=10 AND LEAKS id=100!
}

pub fn main() -> i32 {
    var log: i64 = 0i64;
    trigger(true, log.ref);
    if log == 110i64 { 0i32 } else { log.as(i32) }
}
```
- **Expected**: `luna check` rejects nested field assignment through a `MaybeMoved` parent (`E7402`/`E7408`), OR runtime executes each destructor once (`log == 110`).
- **Actual (`luna-s1-wave18`)**: **`CHECK_RC=0`**, **`O0_RC=20 | O2_RC=20`** (`id=10` dropped **TWICE**, `id=100` dropped **ZERO** times!).

### Repro 2: 100%-Safe `Linear` Leak via Nested Assignment into Moved Parent (`w74_4c_assignplace_linear_leak.fl`)
```flurry
struct LinTok { v: i64 }
impl Linear for LinTok {}
struct Inner { v: LinTok, other: i64 }
struct Outer { inner: Inner, tag: i64 }

fn take_lin(x: Inner) -> LinTok {
    let Inner { v, other: _ } = x;
    v
}

pub fn leak_via_nested_assign(a: LinTok, b: LinTok) -> LinTok {
    var o = Outer { inner: Inner { v: a, other: 1i64 }, tag: 2i64 };
    let ret = take_lin(o.inner);
    o.inner.v = b; -- silently stores Linear `b` into moved `o.inner` -> LEAKED!
    ret
}

pub fn main() -> i32 { 0i32 }
```
- **Expected**: `luna check` rejects writing into moved `o.inner` (`E7402` / `E7409`).
- **Actual (`luna-s1-wave18`)**: **`CHECK_RC=0`**, **`O0_RC=0 | O2_RC=0`** (`b: LinTok` silently leaked!).

---

## Recommended Fix

In `compiler/fcu_verify/src/affine_cleanup.rs:1168-1284` (`ExprView::AssignPlace`):
- When `place.field_count() >= 2`: require the parent prefix (`root` and `first_field`) to be strictly `InitState::Live` (`field_status == 2`)!
- If `root` is `Uninitialized`/`Moved`/`MaybeMoved` OR `first_field` is in `moved_fields`/`maybe_moved_fields` (`field_status != 2`), emit `E7402` (`use/mutation of moved or partially moved local`) rather than emitting an unconditional `DropPartialField` or silently accepting a write into uninitialized storage.
