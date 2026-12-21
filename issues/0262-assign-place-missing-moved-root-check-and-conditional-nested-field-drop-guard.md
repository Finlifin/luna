# Issue 0262: `ExprView::AssignPlace` Missing Moved-Root Diagnostic (`E7402`/`E7409`) and Unconditional Drop on Conditionally Moved Nested Fields

- **Severity**: Sev-0 (Missing `E7401`/`E7402`/`E7409` diagnostics causing duplicate `Drop` calls, `Drop` resource leaks, and silently discarded `Linear` values)
- **Status**: Resolved on branch `swarm/fix-verify` (`ExprView::AssignPlace` rejects assigning into moved/maybe-moved/uninitialized roots (`E7401`/`E7402`) and requires depth >= 2 parent fields to be unconditionally live).
- **Related**: Repro A overlaps `issues/0235-nested-assignplace-on-moved-or-maybe-moved-parent-double-drops-and-leaks-linear.md`; Repros B and C extend it to depth-1 field assignment on a completely `Moved` root (`p.a = ...`, `h.tok = ...`).
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/affine_cleanup.rs:1168-1284` (`ExprView::AssignPlace`: missing validation that `root` is live/partially-initialized, and line `1224` emitting unconditional `DropPartialField` when `field_status == 1 && place.field_count() >= 2`)

## Authoritative Specification
- `docs/resource-management/once-clone-copy.md` & `docs/resource-management/drop-elaboration.md`:
  - Assigning to a field or nested subfield of a moved or uninitialized aggregate must not silently drop/leak the newly stored value or discard a `Linear` obligation (`E7402`/`E7409`).
  - Overwriting a subfield of a conditionally moved field (`field_status == 1`) must either be rejected (`E7401`) or guard the previous subfield drop with the parent field's drop flag so an already-moved subfield is never dropped a second time.

## Minimal Self-Contained Repros

### Repro A — Nested Field Assignment on Conditionally Moved Parent Field Emits Unconditional Drop (`w80_8b_nested_assign_place_conditionally_moved.fl`)
```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct Track { id: u64 }
impl Drop for Track {
    fn drop(*self) -> void {
        let _ = DROPS.fetch_add(self.id.*, AtomicOrdering.seq_cst);
    }
}

struct Inner { header: u64, leaf: Track }
struct Outer { mid: Inner, other: u64 }

fn check_cond_moved_nested_assign(flag: bool) -> u64 {
    var o = Outer {
        mid: Inner { header: 1u64, leaf: Track { id: 10u64 } },
        other: 2u64,
    };
    if flag {
        let _moved = o.mid;
    }
    -- `o.mid` is conditionally moved (`field_status == 1`)!
    -- Must fail with E7401; instead emits unconditional `DropPartialField` on `o.mid.leaf`.
    o.mid.leaf = Track { id: 20u64 };
    return DROPS.load(AtomicOrdering.seq_cst);
}

fn main() -> i32 {
    let before_ret = check_cond_moved_nested_assign(true);
    let after_ret = DROPS.load(AtomicOrdering.seq_cst);
    if before_ret == 20u64 and after_ret == 20u64 { return 42; }
    return after_ret.as(i32);
}
```

### Repro B — Assigning a `Drop` Field on a Completely Moved Root Leaks the Value (`w80_8c_assign_field_of_moved_root.fl`)
```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct Track { id: u64 }
impl Drop for Track {
    fn drop(*self) -> void {
        let _ = DROPS.fetch_add(self.id.*, AtomicOrdering.seq_cst);
    }
}

struct Pair { a: Track, b: Track }

fn check_assign_field_of_moved_root() -> u64 {
    var p = Pair { a: Track { id: 10u64 }, b: Track { id: 20u64 } };
    let _moved = p;
    p.a = Track { id: 99u64 };
    return DROPS.load(AtomicOrdering.seq_cst);
}

fn main() -> i32 {
    let _ = check_assign_field_of_moved_root();
    return DROPS.load(AtomicOrdering.seq_cst).as(i32);
}
```

### Repro C — Assigning a `Linear` Field on a Completely Moved Root Silently Discards the `Linear` Value (`w80_8d_assign_linear_field_of_moved_root.fl`)
```flurry
struct Token { id: i32 }
impl Linear for Token {}
struct Holder { tok: Token, tag: u64 }

fn consume_holder(h: Holder) -> i32 {
    let Holder { tok, tag } = h;
    let Token { id } = tok;
    return id + tag.as(i32);
}

fn main() -> i32 {
    var h = Holder { tok: Token { id: 1 }, tag: 2u64 };
    let r = consume_holder(h);
    h.tok = Token { id: 99 };
    return r;
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra1 --sysroot tmp/formals/deep-audit/library-s1-astra1`:
- **Repro A (`w80_8b`)**:
  - Expected: `luna check` rejects `o.mid.leaf = Track { id: 20u64 };` with `E7401` (assigning subfield of conditionally moved field `o.mid`).
  - Actual: `luna check` exits `0`; compiled binary exits **`O0=42 | O2=42`** (`Track(10)` dropped twice — once on `let _moved = o.mid` and a second time unconditionally on `o.mid.leaf = ...` — and `Track(20)` is leaked with 0 drops).
- **Repro B (`w80_8c`)**:
  - Expected: `luna check` rejects `p.a = Track { id: 99u64 };` with `E7402` (writing to field of moved local `p`).
  - Actual: `luna check` exits `0`; compiled binary exits **`O0=30 | O2=30`** (`Track(99)` is written into the moved slot and never dropped).
- **Repro C (`w80_8d`)**:
  - Expected: `luna check` rejects `h.tok = Token { id: 99 };` with `E7402` / `E7409` (cannot assign into moved root / unconsumed `Linear` value).
  - Actual: `luna check` exits `0`; compiled binary exits **`O0=3 | O2=3`** (`Token { id: 99 }` is silently discarded).

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w80_wave20/verify_w80_soundness.py::verify_0262_assign_place_moved_root_and_cond_nested`:
- 0262-A counterexample: `[field_status = 1, field_depth = 2, parent_was_moved = True]` -> unconditional `DropPartialField` causes duplicate drop.
- 0262-B counterexample: `[root_is_moved = True, rhs_is_linear = True, compiler_rejects_assign_place = False]` -> newly written `Linear`/`Drop` RHS is untracked.

## Root Cause Analysis
In `compiler/fcu_verify/src/affine_cleanup.rs:1175-1268`:
1. **Unconditional drop on conditionally moved nested field (`lines 1224-1229`)**:
   ```rust
   let action = if field_status == 1 && place.field_count() == 1 {
       CleanupAction::DropConditional
   } else {
       CleanupAction::DropPartialField
   };
   ```
   When `o.mid` is conditionally moved (`field_status == 1`) and `place` has depth >= 2 (`o.mid.leaf`), the `if` condition evaluates to `false` and falls into `else { CleanupAction::DropPartialField }`, emitting an *unconditional* drop of `o.mid.leaf` even on the branch where `o.mid` was already moved and dropped. Furthermore, line `1249` (`if place.field_count() == 1`) skips reinitializing `o.mid`'s state, so the newly assigned `Track(20)` is also leaked on the moved branch.
2. **Missing root liveness check (`lines 1175-1198`)**:
   When `root` is `InitState::Moved`, `InitState::MaybeMoved`, or `InitState::Uninitialized` (or when `place.field_count() >= 2` and `first_field` is in `moved_fields`/`maybe_moved_fields`), `AssignPlace` never emits `E7401`/`E7402` and never transitions `root` to `PartialMoved` with the newly written field live, so `p.a = Track { ... }` leaks and `h.tok = Token { ... }` discards a `Linear` value.

## Recommended Fix
1. In `ExprView::AssignPlace`, reject assigning into a `root` in `InitState::Uninitialized`, `InitState::Moved`, or `InitState::MaybeMoved` with `E7401`/`E7402` (unless full partial-initialization tracking is implemented for `root`).
2. When `place.field_count() >= 2`, require `first_field` (and every intermediate field along the projection) to be unconditionally `Live` (`field_status == 2`); reject `field_status == 0` (`E7402`) and `field_status == 1` (`E7401`) so nested field assignment can never drop an already-moved parent field or leak the newly assigned value.
