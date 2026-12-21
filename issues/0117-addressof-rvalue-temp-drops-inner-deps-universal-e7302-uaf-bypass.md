# Issue 0117: Universal Second-Order Bypass of `E7302` (`0073`/`0079`/`0082`) — `ExprView::AddressOf(rvalue_temp)` Discards `inner_deps`, Allowing 1-Line Safe Heap UAF via `(if true { sl } else { sl })[0].*`, `ms.as(Slice<i32>)[0].*`, and `OccupiedEntry`

- **Severity**: Sev-0 (Universal 1-line 100%-safe heap use-after-free bypassing ALL `E7302` container view invalidation checks — `Vec`/`Slice`, `HashMap.OccupiedEntry`, `newtype` over `Slice`, `VecDeque` — on `luna-s1-w34` at both `-O0` and `-O2`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open on `luna-s1-w34` (`sound/fixes@24530a89`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:3410-3431` (`ExprView::AddressOf(target)` evaluates `let inner_deps = self.eval_expr(state, target);` and then **silently drops `inner_deps` without validating or propagating it** whenever `is_rvalue_temp_target(self.body, target)` is `true`!)

## Authoritative Specification

- `docs/resource-management/memory-effects.md` & `docs/resource-management/reachability.md`:
  - Any method call or indexing expression taking `*self` on a temporary rvalue (such as `(if true { sl } else { sl })[0usize]`, `(if true { occ } else { occ }).get()`, or `ms.as(Slice<i32>)[0usize]`) MUST validate that all borrowed memory views carried inside that temporary rvalue are still `Alive` and un-reallocated (`E7302`), and MUST preserve their backing provenance alongside the temporary storage node.

## Minimal Self-Contained Repros

### Repro A — 1-line `if`-expression rvalue bypass on `Vec<i32>` `Slice` (`t1_if_expr_slice_index_uaf.fl` & `t2_if_expr_slice_get_uaf.fl`)

```flurry
use std.collections.Vec;

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(11);
    let sl = v.as_slice();
    var i: i32 = 0;
    while i < 64 { v.push(99); i = i + 1; }
    var churn = Vec<i32>.new();
    churn.push(88);
    let _ = churn.len();
    (if true { sl } else { sl })[0usize].*
}
```

### Repro B — `newtype MySlice = Slice<i32>` `.as(Slice<i32>)` bypass (`nt2_newtype_slice_uaf.fl` & `iso2_newtype_slice_get.fl`)

```flurry
use std.collections.{Vec, Slice};
newtype MySlice = Slice<i32>;

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(11);
    let ms = v.as_slice().as(MySlice);
    var i: i32 = 0;
    while i < 64 { v.push(99); i = i + 1; }
    var churn = Vec<i32>.new();
    churn.push(88);
    let _ = churn.len();
    ms.as(Slice<i32>)[0usize].*
}
```

### Repro C — Second-order bypass of Issue `0079` (`HashMap.OccupiedEntry` after rehash: `t3_if_expr_occupied_entry_uaf.fl`)

```flurry
use std.collections.HashMap;

pub fn main() -> i32 {
    var m = HashMap<i32, i32>.new();
    let _ = m.insert(1, 10);
    m.entry(1) match {
        .occupied(occ) => {
            var i: i32 = 2;
            while i < 64 { let _ = m.insert(i, i * 10); i = i + 1; }
            (if true { occ } else { occ }).get().*
        },
        .vacant(_) => 0,
    }
}
```

## Expected vs Actual Output

- **Expected**: `luna check` MUST reject all 5 repros (`t1`, `t2`, `t3`, `nt2`, `iso2`) with `[E7302] Error: use of invalidated memory view: backing storage of local `v`/`m` may have been reallocated or killed`.
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` = `luna-s1-w34`, `--sysroot tmp/formals/deep-audit/library-s1-w34`):
  - `t1_if_expr_slice_index_uaf.fl`: `luna check` **exit 0**; O0 exit **`88`** | O2 exit **`88`** (freed `Vec` buffer reused by `churn`!)
  - `t2_if_expr_slice_get_uaf.fl`: `luna check` **exit 0**; O0 exit **`88`** | O2 exit **`88`**!
  - `nt2_newtype_slice_uaf.fl`: `luna check` **exit 0**; O0 exit **`88`** | O2 exit **`88`**!
  - `iso2_newtype_slice_get.fl`: `luna check` **exit 0**; O0 exit **`88`** | O2 exit **`88`**!
  - `t3_if_expr_occupied_entry_uaf.fl`: `luna check` **exit 0**; O0 exit **`0`** (freed `HashMap` bucket!) | O2 exit **`0`**!
  - Formal Z3 proof in `tmp/formals/deep-audit/round-84a05d05/verify_w19_soundness.py` (T1, T2 PASS).

## Root Cause Analysis

In `compiler/fcu_verify/src/memory_effects.rs:3361-3432`:
- When `AddressOf(target)` targets a direct local (`self.resolve_root_local(target)` = `Some(...)`), lines 3368–3383 validate all stale `state.local_deps[local]` (triggering `E7302`).
- However, when `target` is ANY rvalue expression (`If`, `Match`, `Block`, `Conversion` like `ms.as(Slice<i32>)`, etc.) matching `is_rvalue_temp_target(self.body, target)`:
  ```rust
  let inner_deps = self.eval_expr(state, target);
  if is_rvalue_temp_target(self.body, target) {
      let tid = state.alloc_temp_node(expr);
      let mut out = DepSet::new();
      insert_dep(&mut out, ViewDep { node: tid, ... });
      out
  }
  ```
  `inner_deps` is **never validated via `self.check_dep_valid(state, d, expr)`** and **never propagated into `out` (or attached to `tid`)**! Because `tid` stays alive until the end of the current statement, any same-statement dereference or `*self` method call (`[0usize].*`, `.get(0usize)`, `.get().*`) silently accesses freed heap memory!

## Recommended Fix

In `ExprView::AddressOf(target)` (`compiler/fcu_verify/src/memory_effects.rs:3410-3431`):
1. Immediately validate every dep `d` in `inner_deps` via `self.check_dep_valid(state, d, expr)` (checking `gen_stale || int_stale || dead`) whenever `is_rvalue_temp_target` takes a pointer to a view-carrying temporary rvalue!
2. Also union `inner_deps` into `out` (and call `self.record_comp_deps(&out)`) so any return value derived from the temporary pointer (`&self` / `&self.buffer()`) inherits BOTH the temporary-lifetime bound AND the underlying backing container's generation/interior_generation!
