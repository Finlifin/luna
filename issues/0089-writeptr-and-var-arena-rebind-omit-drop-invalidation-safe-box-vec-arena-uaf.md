# Issue 0089: `WritePtr` Overwriting `Drop` Containers (`bp.* = ...`, `vp.* = ...`) and Rebinding `var arena` Omit Drop Invalidation — 100% Safe Heap UAF on `Box`, `Vec`, `String`, and `ArenaAllocator`

- **Severity**: Critical (Sev-0 Heap Use-After-Free & Cross-Allocator Corruption)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `sound/fixes@5992ce01` / `luna-s1-w12`)
- **Affected Subsystem**: `compiler/fcu_verify/src/memory_effects.rs`
  - `ExprView::WritePtr` (`L3331–3368`)
  - `ExprView::AssignLocal` (`L2814–2836`) & runtime-dependent `quote` env dependency strength
- **Authoritative Spec Citations**:
  - `docs/resource-management/bindings.md` (overwriting a live value runs `Drop` on the old value before installing the new one)
  - `docs/resource-management/memory-effects.md` & `docs/resource-management/reachability.md` (dropping/freeing a container's backing storage must invalidate all active views derived from it with `E7302`)

---

## Summary

Two critical omissions in `compiler/fcu_verify/src/memory_effects.rs` allow **100% safe Flurry code** to drop and free the heap buffer of a live container (`Box<T>`, `Vec<T>`, `String`, `ArenaAllocator`) while a borrowed view (`*T`, `Slice<T>`, `str`, or `Box<T, .allocator = arena.ref>`) still points into the freed memory:

1. **Defect A — `ExprView::WritePtr` (`L3362–3368`) Forgets `type_may_own_drop_resource` Invalidation**:
   - Direct local overwrite (`ExprView::AssignLocal`, `L2821–2836`) properly checks:
     ```rust
     if is_enum {
         state.invalidate_layout(nid, expr);
         state.bump_interior_generation(nid, expr);
     } else if type_may_own_drop_resource(self.pt.fcu, loc_ty, 0) {
         state.bump_interior_generation(nid, expr);
     }
     ```
     So `b = Box<i32>.new(10i32);` and `v = Vec<i32>.new();` ARE rejected with `E7302` when `p = b.as_ptr()` or `sl = v.as_slice()` is still live.
   - **However, `ExprView::WritePtr` (`L3362–3368`) ONLY has the `if is_enum` branch and completely omits `else if type_may_own_drop_resource(...)`!**
   - Consequently, overwriting **ANY** `Drop`-owning container through a pointer (`let bp = b.ref; bp.* = Box<i32>.new(10i32);` or `let vp = v.ref; vp.* = Vec<i32>.new();`) runs `Drop` and **frees the old heap buffer** with **ZERO `E7302` diagnostics** — immediately causing **100%-safe heap UAF** at both `--opt-level 0` and `--opt-level 2` (`rc=99`)!
2. **Defect B — Rebinding `var arena = ArenaAllocator.new()` Fails to Invalidate Live `Box<..., .allocator = arena.ref>` (`L2821–2836`)**:
   - Dropping `arena` at scope exit IS caught (`E7302`).
   - However, overwriting `arena = ArenaAllocator.new();` drops & frees all slabs of the old `ArenaAllocator` while bumping ONLY `arena`'s `interior_generation`. Because `b`'s reachability dependency on `arena` (created via `arena.ref`) has `interior_generation: None` (checking `dep.generation`, not `interior_generation`), `b` is **NOT invalidated**!
   - `b.get()` reads freed & reallocated memory (`run O0/O2: rc=99`), and when `b` later drops it calls `deallocate` on the **new** `arena` with an address from the **old** `arena`! (Companion runtime bug to design question `DR-0001`.)

---

## Minimal Self-Contained Repros

### Repro 1: `Box<i32>` Overwritten via `bp.* = ...` While `p = b.as_ptr()` Is Live (Safe Heap UAF)
File: `tmp/formals/deep-audit/round-84a05d05/w10_probes/overwrite_box_via_ptr_uaf.fl`
```flurry
use std.mem.Box;

pub fn main() -> i32 {
    var b = Box<i32>.new(42i32);
    let p = b.as_ptr();
    let bp = b.ref;
    -- Overwriting `*Box<i32>` via pointer DROPS & FREES old `b`!
    bp.* = Box<i32>.new(10i32);
    let b2 = Box<i32>.new(99i32);
    let r = p.*;
    let _ = b2;
    r
}
```

### Repro 2: `Vec<i32>` Overwritten via `vp.* = ...` While `sl = v.as_slice()` Is Live (Safe Heap UAF)
File: `tmp/formals/deep-audit/round-84a05d05/w10_probes/overwrite_vec_via_ptr_uaf.fl`
```flurry
use std.collections.Vec;

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(42i32);
    let sl = v.as_slice();
    let vp = v.ref;
    vp.* = Vec<i32>.new();
    var v2 = Vec<i32>.new();
    v2.push(99i32);
    let r = sl.get(0usize) match { x? => x, null => 0i32 };
    let _ = v2;
    r
}
```

### Repro 3: Rebinding `var arena = ArenaAllocator.new()` While `Box` Is Live (Safe Heap UAF)
File: `tmp/formals/deep-audit/round-84a05d05/w10_probes/rdep_var_arena_rebind_uaf.fl`
```flurry
use std.mem.{ArenaAllocator, Box};

pub fn main() -> i32 {
    var arena = ArenaAllocator.new();
    let b = Box<i32, .A = ArenaAllocator, .allocator = arena.ref>.new(42i32)! { _ => return 1i32 };
    arena = ArenaAllocator.new();
    var other = ArenaAllocator.new();
    let _b2 = Box<i32, .A = ArenaAllocator, .allocator = other.ref>.new(99i32)! { _ => return 2i32 };
    b.get()
}
```

### Formal Z3 Counterexample
Script: `tmp/formals/deep-audit/round-84a05d05/verify_w10_soundness.py`
```text
[Issue 0089A: WritePtr Drop overwrite omits interior_gen bump] sat [target_is_enum = False,
 target_owns_drop_heap = True]
[Issue 0089B: var arena rebind drops slabs without invalidating Box] sat [arena_rebound_drops_slabs = True,
 assign_bumps_gen = False,
 box_dep_has_interior_gen = False]
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (`luna-s1-w12`, `sound/fixes@5992ce01`) and `--sysroot tmp/formals/deep-audit/library-s1-w12`:

- **Expected**: All 3 repros MUST be rejected by `luna check` with `[E7302] use of invalidated memory view` (and Repro 1/2 also with `E7403` when overwriting an actively borrowed container).
- **Actual**:
  - Repro 1 (`overwrite_box_via_ptr_uaf.fl`): `check rc=0`; `run O0`: **`99`**, `run O2`: **`99`**!
  - Repro 2 (`overwrite_vec_via_ptr_uaf.fl`): `check rc=0`; `run O0`: **`99`**, `run O2`: **`99`**!
  - Repro 3 (`rdep_var_arena_rebind_uaf.fl`): `check rc=0`; `run O0`: **`99`**, `run O2`: **`99`**!

---

## Root Cause & Recommended Fix

1. **`ExprView::WritePtr` (`compiler/fcu_verify/src/memory_effects.rs:3362–3368`)**:
   - Mirror `ExprView::AssignLocal` (`L2821–2836`): whenever `WritePtr` writes a value of type `val_ty` where `type_may_own_drop_resource(self.pt.fcu, val_ty, 0)` (including overwriting either a whole local or a struct field containing a `Drop` container!), call `state.bump_interior_generation(dep.node, expr)` (and if overwriting a `Drop`-owning allocator referenced by runtime-dependent `quote` env values, bump `generation` as well!).
2. **`ExprView::AssignLocal` (`L2821–2836`) for runtime-dependent allocator locals**:
   - When `root` is referenced by a live runtime-dependent `quote` environment (e.g. `Box<..., .allocator = arena.ref>`) and `root` is overwritten (`arena = ...`), bump `state.bump_generation(nid, expr)` (or anchor runtime-dependent env views with `interior_generation = Some(node.interior_generation)`) so any container bound to the old `arena` is immediately invalidated with `E7302` (and also forbid whole-binding overwrite of a `var` referenced by a live runtime-dependent type pending author ruling on `DR-0001`).
