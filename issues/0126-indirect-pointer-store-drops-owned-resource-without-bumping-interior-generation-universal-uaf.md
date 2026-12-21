# Issue 0126: Indirect Pointer Store (`pb.* = new_val` & Helper Functions) Drops Owned Backing Storage Without Bumping `interior_generation` — Universal 5-Line Safe Heap UAF Across `Box`, `Vec`, `String`, `HashMap`

- **Severity**: Sev-0 (Universal 5-Line 100% Safe Heap Use-After-Free in `fcu_verify`, No `unsafe`, No Closures, No Stdlib Bug)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `sound/fixes@24530a89` / `luna-s1-w34`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:3342-3369` (`ExprView::Store` checks ONLY `is_enum`, omitting `else if type_may_own_drop_resource(self.pt.fcu, val_ty, 0) { state.bump_interior_generation(dep.node, expr); }` that `ExprView::AssignPlace` has at lines 2875-2877!)
  - `compiler/fcu_verify/src/memory_effects.rs` (interprocedural summary for helper functions like `fn replace_box(pb: *Box<i32>) { pb.* = Box.new(22); }` does not propagate `kill` / `bump_interior_generation` on written `Drop`-owning pointer parameters to callers!)
  - `compiler/fcu_verify/src/memory_effects.rs:8958-9040` (`type_may_own_drop_resource_inner` returns `false` for `TermData::Rigid`/`Bound`, missing generic `fn replace_generic<T>(p: *T, v: T) { p.* = v; }`)

## Authoritative `docs/` Citation

- [`docs/memory/reachability.md`](../docs/memory/reachability.md): Overwriting a value that owns heap/backing storage (whether directly via `b = ...` or indirectly through a pointer `pb.* = ...` or helper function `replace(b.ref)`) drops the previous owner and MUST invalidate all live memory views into its backing storage (`E7302`).

## Minimal Self-Contained Repros

### Repro 1 — 5-Line Safe `Box<i32>` Heap UAF via Direct Pointer Store (`ptr_overwrite_box_uaf.fl`)

```flurry
use std.mem.Box;

pub fn main() -> i32 {
    var b = Box<i32>.new(11);
    let p_val = b.as_ptr();
    let pb: *Box<i32> = b.ref;
    -- Overwriting *pb drops old Box<i32>(11) and FREES its heap block while p_val is STILL LIVE!
    pb.* = Box<i32>.new(22);
    let _reuse = Box<i32>.new(88);
    p_val.*
}
```

### Repro 2 — Safe `Box<i32>` Heap UAF via Helper Function (`ptr_overwrite_via_helper_uaf.fl`)

```flurry
use std.mem.Box;

fn replace_box(pb: *Box<i32>) {
    pb.* = Box<i32>.new(22);
}

pub fn main() -> i32 {
    var b = Box<i32>.new(11);
    let p_val = b.as_ptr();
    replace_box(b.ref);
    let _reuse = Box<i32>.new(88);
    p_val.*
}
```

### Repro 3 — Safe `Vec<i32>` Slice Heap UAF via Pointer Store (`ptr_overwrite_vec_slice_uaf.fl`)

```flurry
use std.collections.Vec;

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(11);
    let sl = v.as_slice();
    let pv: *Vec<i32> = v.ref;
    -- Overwriting *pv drops old Vec (freeing its heap buffer) while `sl` is STILL LIVE!
    pv.* = Vec<i32>.new();
    var decoy = Vec<i32>.new();
    decoy.push(77); decoy.push(77); decoy.push(77); decoy.push(77);
    sl[0usize].*
}
```

## Expected vs Actual Output

Commands executed with `tmp/formals/deep-audit/luna-current` (`sound/fixes@24530a89`, `--sysroot tmp/formals/deep-audit/library-s1-w34`):

| Repro | Expected | Actual |
|---|---|---|
| Control (`direct_reassign_box_uaf.fl`: `b = Box.new(22)`) | `E7403` / `E7302` | `E7403` + `E7302` (correctly rejected) |
| `ptr_overwrite_box_uaf.fl` (`pb.* = Box.new(22)`) | `E7302` invalidated memory view on `p_val.*` | **`PO_BOX_CHECK=0`**, **`POB_O0=88`**, **`POB_O2=88`** (reads freed heap!) |
| `ptr_overwrite_via_helper_uaf.fl` (`replace_box(b.ref)`) | `E7302` invalidated memory view on `p_val.*` | **`HELPER_PO_CHECK=0`**, **`HPO_O0=88`**, **`HPO_O2=88`** (reads freed heap!) |
| `ptr_overwrite_vec_slice_uaf.fl` (`pv.* = Vec.new()`) | `E7302` invalidated memory view on `sl[0usize].*` | **`PV_CHECK=0`**, **`PV_O0=77`**, **`PV_O2=77`** (reads freed heap!) |

## Formal Z3 Proof

Verified via `python3 tmp/formals/deep-audit/round-84a05d05/verify_w24_soundness.py` (2/2 PASS):
- `[PASS 1]` Direct vs indirect store asymmetry proven: `direct_post_ig = 1 != view_ig(0)` (rejected) while `indirect_post_ig = 0 == view_ig(0)` with `backing_freed = True` (accepted!).
- `[PASS 2]` Interprocedural helper store UAF proven: `replace_box(b.ref)` frees heap without bumping caller `b`'s `interior_generation`.

## Root Cause Analysis

Compare `ExprView::AssignPlace` (`compiler/fcu_verify/src/memory_effects.rs:2871-2877`) with `ExprView::Store` (`compiler/fcu_verify/src/memory_effects.rs:3362-3368`):

- `AssignPlace` (`b = Box.new(22)`):
  ```rust
  if state.nodes[nid.0 as usize].is_enum || type_is_enum(self.pt.fcu, val_ty) {
      state.invalidate_layout(nid, expr);
      state.bump_interior_generation(nid, expr);
  } else if type_may_own_drop_resource(self.pt.fcu, val_ty, 0) {
      state.bump_interior_generation(nid, expr);
  }
  ```
- `Store` (`pb.* = Box.new(22)`):
  ```rust
  if is_enum
      && dep.strength != DepStrength::LayoutStable
      && dep.field == FootprintEntry::WHOLE_SLOT
  {
      state.invalidate_layout(dep.node, expr);
      state.bump_interior_generation(dep.node, expr);
  }
  ```
  1. `ExprView::Store` **completely omits** the `else if type_may_own_drop_resource(self.pt.fcu, val_ty, 0)` branch! Thus overwriting ANY `Box`, `Vec`, `String`, `HashMap`, `CString`, `PathBuf`, `BinaryHeap`, `Rc`, `Arc`, or `Drop`-owning struct through a pointer (`pb.* = ...`) drops the previous value and frees its backing heap storage without bumping `interior_generation` on `dep.node`.
  2. Similarly, in `FnVerificationSummary` / call-site summary application, writing a `Drop`-owning value through a pointer parameter (`fn replace_box(pb: *Box<i32>) { pb.* = Box.new(22); }`) does not record a `kill` / `interior_generation` bump on that parameter (unlike enum overwrites, which do propagate `E7303` through `clobber_enum(e.ref)`!).
  3. Furthermore, `type_may_own_drop_resource_inner` (`memory_effects.rs:8958-9040`) returns `false` for `TermData::Rigid`/`TermData::Bound`, which would also let generic `fn replace<T>(p: *T, v: T) { p.* = v; }` bypass invalidation unless generic `T` (not constrained `T :- Copy`) is conservatively treated as potentially `Drop`-owning!

## Recommended Fix

1. In `ExprView::Store` (`compiler/fcu_verify/src/memory_effects.rs:3362-3368`), add `else if type_may_own_drop_resource(self.pt.fcu, val_ty, 0) { state.bump_interior_generation(dep.node, expr); }` (and if `dep.node` is a `Param` slot, record an interior-kill / `kill` effect on that parameter in `FnVerificationSummary` so helper calls like `replace_box(b.ref)` also bump `interior_generation` at the call site!).
2. In `type_may_own_drop_resource_inner` (`memory_effects.rs:8958-9040`), treat unconstrained `TermData::Rigid` / `TermData::Bound` (not proven `Copy`) as conservatively `true` so generic `fn replace<T>(p: *T, v: T) { p.* = v; }` also invalidates views into `p`.
