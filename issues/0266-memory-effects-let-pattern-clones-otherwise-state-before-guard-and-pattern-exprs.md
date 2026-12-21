# Issue 0266: `memory_effects` `LetPattern` Clones `otherwise_state` Before Evaluating Guard and Pattern Expressions, Dropping View Invalidations in `else`

- **Severity**: Sev-0 (Missing `E7302` / `E7303` diagnostics inside `let pat if guard = expr else { ... }`, allowing dereference of invalidated enum payloads and freed `Vec` buffers at `-O0` and `-O2`)
- **Status**: Resolved on `swarm/fix-verify` (`fcu_verify/src/memory_effects.rs`: join post-pattern/post-guard state into `otherwise_state` before evaluating `otherwise`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:3532-3627` (`ExprView::LetPattern` clones `otherwise_state` at line `3583` before `bind_pattern_deps` at line `3584` and `eval_expr(state, guard)` at line `3618`)

## Authoritative Specification
- `docs/control-flow/pattern-matching/index.md:281, 429` & `docs/resource-management/memory-effects.md`:
  - In `let pat if guard = expr else { ... }`, if `pat` matches and `guard` runs and evaluates to `false` (or an embedded `PatView::Then` / `PatView::Guard` expression executes before failing), all memory effects (buffer kills, enum layout invalidations, pointer writes) performed during pattern/guard evaluation have already occurred before entering `else { ... }` and must invalidate affected views (`E7302` / `E7303`).

## Minimal Self-Contained Repro (`w82_3_let_pattern_guard_memory_effects.fl`)
```flurry
use std.collections.Vec;

enum TagPtr {
    ptr(*u64),
    num(usize),
}

enum One {
    a(u64),
    b,
}

fn overwrite_enum_false(ep: *TagPtr) -> bool {
    ep.* = TagPtr.num(1usize);
    return false;
}

fn clear_vec_false(vp: *Vec<u64>) -> bool {
    vp.clear();
    vp.shrink_to_fit();
    return false;
}

fn test_let_guard_enum_else() -> u64 {
    var x: u64 = 42u64;
    var en = TagPtr.ptr(x.ref);
    let one = One.a(1u64);
    en.ref match {
        TagPtr.ptr(q) => {
            let One.a(_n) if overwrite_enum_false(en.ref) = one else {
                -- `en` was overwritten in the failing guard before entering `else`!
                return q.*.*;
            };
            return 0u64;
        },
        TagPtr.num(_) => return 0u64,
    }
}

fn test_let_guard_vec_else() -> u64 {
    var v = Vec<u64>.new();
    v.push(11u64);
    v.push(22u64);
    let p? = v.get_ref(0usize) else { return 0u64; };
    let one = One.a(1u64);
    let One.a(_n) if clear_vec_false(v.ref) = one else {
        -- `v` was cleared & shrunk in the failing guard before entering `else`!
        return p.*;
    };
    return 0u64;
}

fn main() -> i32 {
    let a = test_let_guard_vec_else();
    let b = test_let_guard_enum_else();
    return (a +% b).as(i32);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Expected**: `luna check` must reject `test_let_guard_enum_else` with `E7303` (use of `q` after enum layout invalidation) and `test_let_guard_vec_else` with `E7302` (use of `p` after `v.clear()`/`v.shrink_to_fit()`).
- **Actual**: `luna check` exits `0` with zero diagnostics; compiled binary exits **`O0=139 | O2=139`** (dereferencing `1usize` as `*u64` after reading freed `Vec` memory).

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w82_wave22/verify_w82_soundness.py::verify_0266_memory_effects_let_pattern_guard_otherwise`:
- Counterexample: `[guard_invalidates_view = True, guard_returns_false = True, otherwise_cloned_before_guard = True]` -> `else` fails to observe the invalidation.

## Root Cause Analysis
In `compiler/fcu_verify/src/memory_effects.rs:3583-3625`:
```rust
let mut otherwise_state = state.clone();
self.bind_pattern_deps(state, pattern, ...);
...
if guard.is_some() {
    self.eval_expr(state, guard);
}
if otherwise.is_some() {
    self.eval_expr(&mut otherwise_state, otherwise);
```
`otherwise_state` is cloned **before** `bind_pattern_deps` (which evaluates embedded `PatView::Then` and `PatView::Guard` expressions) and **before** `self.eval_expr(state, guard)`. Unlike `ExprView::Match` (`lines 3887-3902`, fixed in Issue `0076`), `ExprView::LetPattern` never joins the post-pattern / post-guard `state` into `otherwise_state` before checking `otherwise`. Therefore every buffer kill, enum layout invalidation, and pointer mutation executed in `pattern` or `guard` is invisible to `else { ... }`.

## Recommended Fix
In `compiler/fcu_verify/src/memory_effects.rs:3583-3626`:
When `guard.is_some()` or `pattern_has_embedded_expr(self.body, pattern)`, after evaluating `bind_pattern_deps` and `guard` on `state`, if `!state.diverged`, join `state` into `otherwise_state` (`otherwise_state.join_from(state)`, or replace `otherwise_state = state.clone()` when `pattern` is irrefutable) before evaluating `otherwise`. (This complements Issue `0256` in `affine_cleanup.rs`.)
