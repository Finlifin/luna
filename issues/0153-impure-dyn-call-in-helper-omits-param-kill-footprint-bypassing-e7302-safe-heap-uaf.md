# Issue 0153: Impure `DynCall` on a `dyn Trait` Parameter Never Records `FootprintKind::Kill` — Passing `dyn Trait` to Any Helper Function Bypasses `E7302`/`E7301` (`O0=88 | O2=88` Safe Heap UAF)

- **Severity**: **Sev-0** (100% safe heap use-after-free bypassing both `E7302` and Wave 8's `0142` `E7301` boundary check whenever a `dyn Trait` method is invoked inside a helper function)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` (reproduced on `sound/fixes@90d3e8f2` / `luna-s1-w7`, `--sysroot library-s1-w7`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:4625-4702` (`ExprView::DynCall` bumps local `interior_generation`/`layout_epoch` on `nodes_to_inval`, but **never** calls `self.record_footprint_guarded(FootprintEntry { kind: FootprintKind::Kill, root_kind: FootprintRootKind::Param, ... })` for `ResourceOrigin::Param(p_slot)` nodes in `nodes_to_inval`!)

---

## Authoritative Semantics

- **`docs/resource-management/memory-effects.md` & `docs/traits/dynamic-interfaces.md:19, 41`**:
  - A borrowed `dyn Trait` object (`h.ref.dyn(Mutator)`) retains a dependency on its target `h`.
  - Calling an unannotated impure method `m.mutate()` on a `dyn Trait` may arbitrarily mutate and reallocate (`kill`) buffers owned by `m`'s underlying object (or any mutable pointer argument passed to `m.mutate(v)`).
  - Wrapping `m.mutate()` in a private or public helper function (`fn call_mut(m: dyn Mutator) { m.mutate(); }`) MUST preserve that `kill` effect across the call boundary (triggering `E7302` in callers holding views into `h`, and `E7301` on unannotated `pub fn` helpers), matching the inter-procedural rule fixed for indirect closure/fn-pointer calls in Issue `0128`.

---

## Minimal Self-Contained Repros

### Repro A: Private Helper Calling `m.mutate()` on `dyn Mutator` (`check=0`, `O0=88 | O2=88`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w34b/dyn1_dyn_trait_mut_vec_uaf.fl`:

```flurry
use std.collections.Vec;

trait Mutator {
    fn mutate(*self);
}

struct VecHolder {
    v: Vec<i32>,
}

impl Mutator for VecHolder {
    fn mutate(*self) {
        for i in 0..64 {
            self.v.push(99);
        }
    }
}

fn call_mut(m: dyn Mutator) {
    m.mutate();
}

fn main() -> i32 {
    var h = VecHolder { v: Vec<i32>.new() };
    h.v.push(10);
    let p? = h.v.get_ref(0usize) else { return 1; };
    let d: dyn Mutator = h.ref.dyn(Mutator);
    call_mut(d);                 -- Reallocates & frees `h.v` buffer without invalidating `p`!
    var spray = Vec<i32>.new();
    spray.push(88);
    spray.push(88);
    spray.push(88);
    spray.push(88);
    let res = p.*;               -- 100% SAFE HEAP USE-AFTER-FREE!
    let _ = spray.len();
    res
}
```

### Repro B: Public Helper `pub fn call_mut_pub(m: dyn Mutator)` (`check=0`, `O0=88 | O2=88`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w34b/dyn1b_pub_fn_dyn_mut_uaf.fl`:
- Identical to Repro A with `pub fn call_mut_pub(m: dyn Mutator) { m.mutate(); }`: bypasses **both** `E7301` (because `self.output.footprint` has zero `FootprintKind::Kill` entries!) and caller `E7302` -> **`check=0 | O0=88 | O2=88`**.

(Contrast: calling `d.mutate()` directly inside `main()` (`dyn5_dyn_method_drops_self_view_uaf.fl`) IS properly rejected with `E7302`, proving the bug is specifically the missing `FootprintKind::Kill` recording for `ResourceOrigin::Param` in `DynCall`!)

---

## Expected vs Actual Output

### Expected
- Repro A (`fn call_mut(m: dyn Mutator)`) MUST be rejected at `p.*` with **`E7302`** (backing storage of `h` may have been reallocated or killed).
- Repro B (`pub fn call_mut_pub(m: dyn Mutator)`) MUST be rejected with **`E7301`** (missing `outcomes kill(...)`) or **`E7302`** at the caller.

### Actual (on `luna-s1-w7` / `sound/fixes@90d3e8f2`)
```text
dyn1_dyn_trait_mut_vec_uaf.fl:  check=0 | O0=88 | O2=88  (expected 10 / E7302!)
dyn1b_pub_fn_dyn_mut_uaf.fl:    check=0 | O0=88 | O2=88  (expected 10 / E7301+E7302!)
```

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w34b/verify_w34b_soundness.py`:
- **SAT (unsound)**: `dyn_mutates_param = True`, `records_param_kill = False` => `view_dangling = True && !caller_e7302`.
- **UNSAT (soundness restored)**: recording `FootprintKind::Kill` for every `ResourceOrigin::Param(p_slot)` in `nodes_to_inval` makes `dyn_mutates_param && !caller_e7302` unsatisfiable.

---

## Root Cause Analysis

In `compiler/fcu_verify/src/memory_effects.rs:4625-4702`, `ExprView::DynCall` collects all affected resource nodes (receiver `recv_all_deps`, mutable pointer arguments, unseparated aliasing params, and global statics) into `nodes_to_inval`, and then executes:

```rust
for nid in nodes_to_inval {
    state.bump_interior_generation(nid, expr);
    state.invalidate_layout(nid, expr);
}
```

Unlike indirect closure/fn-pointer calls (fixed in Issue `0128`), `ExprView::DynCall` **never records a `FootprintKind::Kill` entry in `self.output.footprint`** when `nid`'s `origin` is `ResourceOrigin::Param(p_slot)` (nor `FootprintKind::Write` / `Read`)! Consequently:
1. `call_mut(m: dyn Mutator)` exports an empty `Kill` footprint to callers, so `call_mut(d)` in `main()` never bumps `h`'s interior generation -> `p.*` bypasses `E7302`.
2. `pub fn call_mut_pub(m: dyn Mutator)` has no `FootprintKind::Kill` entry in `self.output.footprint`, so `0142`'s public-boundary check also never emits `E7301`.
3. The exact same omission also affects mutable pointer arguments passed through a helper into a `DynCall` (e.g., `fn helper(m: dyn Grower, v: *Vec<i32>) { m.grow(v); }`).

---

## Recommended Fix

1. **Record `FootprintKind::Kill` (and `Write`/`Read`) for `ResourceOrigin::Param(p_slot)` in `ExprView::DynCall` (`compiler/fcu_verify/src/memory_effects.rs:4698-4702`)**:
   - Mirror the Issue `0128` indirect-call logic: for every `nid` in `nodes_to_inval` whose `state.nodes[nid].origin` is `ResourceOrigin::Param(p_slot)`, call `self.record_footprint_guarded` with:
     - `FootprintEntry { kind: FootprintKind::Kill, root_kind: FootprintRootKind::Param, slot: p_slot, field_or_target: INTERIOR_SUBVIEW_FIELD }` (and `Write` / `Read` as appropriate, plus `self.param_written[p_slot] = true` if pointer).
   - Also check that at caller sites passing a `dyn Trait` value `d` (which carries `local_deps` pointing to `h`), relocating `FootprintKind::Kill` on parameter `m: dyn Mutator` properly walks `d`'s `arg_deps` (including `local_deps` of `d`) to bump `h`'s `interior_generation`!
2. **Regression tests**:
   - Negative tests for Repro A (`fn call_mut(m: dyn Mutator)` -> `E7302`), Repro B (`pub fn call_mut_pub(m: dyn Mutator)` -> `E7301`/`E7302`), and mutable-pointer-arg `fn helper(m: dyn Grower, v: *Vec<i32>) { m.grow(v); }` -> `E7302`.
   - Positive test confirming a `pure` trait method (`pure fn read(*self) -> i32`) called through `fn call_read(r: dyn Reader) -> i32` does **not** falsely invalidate views into `h`.
