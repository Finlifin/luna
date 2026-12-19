# Issue 0077: `memory_effects.rs` Evaluates Short-Circuit `And`/`Or` Sequentially — One Line (`false and do { return ... }`) Disables All Reachability, Stack-Escape (`E7306`), and UAF (`E7302`) Checks for the Rest of the Function

- **Severity**: Critical (Sev-0 Complete Memory-Safety Verifier Bypass)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `dev@84a05d05`)
- **Affected Subsystem**: `compiler/fcu_verify/src/memory_effects.rs` (`ExprView::And` / `ExprView::Or`, `L5028–5035`)
- **Authoritative Spec Citations**:
  - `docs/resource-management/reachability.md` & `docs/resource-management/pointers.md` (local stack addresses must never escape their function; dangling pointers must never be dereferenced in safe code)
  - `docs/program-verification/safety.md` (safe code must enforce reachability across all reachable control-flow paths)

---

## Summary

In `compiler/fcu_verify/src/memory_effects.rs:5028–5035`, short-circuit boolean operators `ExprView::And(left, right)` and `ExprView::Or(left, right)` are lumped together with non-short-circuit binary arithmetic operators and evaluated **sequentially on the same `&mut state`**:

```rust
ExprView::IntBinary { left, right, .. }
...
| ExprView::And(left, right)
| ExprView::Or(left, right)
| ExprView::BitIndex(left, right)
| ExprView::BitConcat(left, right) => {
    self.eval_expr(state, left);
    self.eval_expr(state, right);
    DepSet::new()
}
```

Because `right` is only conditionally executed at runtime (skipped when `left == false` for `and`, or `left == true` for `or`), evaluating `right` directly onto `&mut state` causes **two catastrophic soundness failures** in 100% safe Flurry code:

1. **Defect A — Complete Verifier Kill-Switch (`state.diverged = true` Leak)**:
   - Writing a single line `let _ = false and do { return fallback; };` (or `true or do { return fallback; }`) causes `self.eval_expr(state, right)` to set **`state.diverged = true`** on the outer `state`!
   - Even though `right` NEVER executes at runtime, every subsequent statement in the function is treated as unreachable by `memory_effects.rs` — **silently disabling ALL `E7306` (local address escape), `E7302` (use-after-free), `E7307` (`separated` violation), and `pure` write checks for the entire rest of the function!**
   - A function can trivially return `local.ref` (dangling stack pointer), clobber its stack frame, and dereference garbage (`run O0: rc=99`, `run O2: rc=232` UB divergence).
2. **Defect B — Phantom Strong Update Hides Dangling Pointer**:
   - Even without diverging, `let _ = false and do { p = safe.ref; true };` performs a **strong update** replacing `state.local_deps[p]` with `{safe}`, completely erasing `p`'s dependency on dead inner-scope local `dead` — even though `p` still points to `dead` at runtime (`check rc=0`, safe stack UAF)!

---

## Minimal Self-Contained Repros

### Repro 1: Single-Line `memory_effects` Kill-Switch Returning Dangling Stack Pointer
File: `tmp/formals/deep-audit/round-84a05d05/w6_probes/shortcircuit_diverge_disables_memory_effects.fl`
```flurry
fn make_dangling_stack_ptr(fallback: *i32) -> *i32 {
    let flag: bool = false;
    let _ = flag and do {
        return fallback;
    };
    -- `state.diverged` is now `true` in memory_effects.rs!
    -- Returning a pointer to a local stack variable passes WITHOUT E7306!
    var local: i32 = 42i32;
    local.ref
}

fn clobber_stack() -> i32 {
    var arr: Array<i32, 32> = [99i32, 99i32, 99i32, 99i32, 99i32, 99i32, 99i32, 99i32,
                               99i32, 99i32, 99i32, 99i32, 99i32, 99i32, 99i32, 99i32,
                               99i32, 99i32, 99i32, 99i32, 99i32, 99i32, 99i32, 99i32,
                               99i32, 99i32, 99i32, 99i32, 99i32, 99i32, 99i32, 99i32];
    arr[0].*
}

pub fn main() -> i32 {
    var safe: i32 = 1i32;
    let p = make_dangling_stack_ptr(safe.ref);
    let _ = clobber_stack();
    p.*
}
```

### Repro 2: Phantom Strong Update Erasing Dependency on Dead Local
File: `tmp/formals/deep-audit/round-84a05d05/w6_probes/shortcircuit_strong_update_hides_dangling_ptr.fl`
```flurry
pub fn main() -> i32 {
    var safe: i32 = 10i32;
    var p: *i32 = safe.ref;
    do {
        var dead: i32 = 42i32;
        p = dead.ref;
        let flag: bool = false;
        let _ = flag and do {
            p = safe.ref;
            true
        };
    };
    -- `p` STILL points to dead stack variable `dead`!
    p.*
}
```

### Formal Z3 Counterexample
Script: `tmp/formals/deep-audit/round-84a05d05/verify_w6_soundness.py`
```text
[Issue 0077: memory_effects short-circuit diverge disables all UAF/escape checks] sat [post_stmt_reachable_at_runtime = True,
 lhs_val = False,
 rhs_executes = False,
 rhs_diverges = True,
 verifier_marks_post_diverged = True]
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (`dev@84a05d05`) and clean sysroot `tmp/formals/deep-audit/round-84a05d05/library`:

- **Expected**:
  - Repro 1: rejected with `[E7306] cannot return pointer or view referencing local 'local'`.
  - Repro 2: rejected with `[E7302] use of invalidated memory view: local 'dead' was dropped when its scope ended`.
- **Actual**:
  - Repro 1: `luna check` exits **`0`**; `run O0` exits **`99`** (reads clobbered stack frame); `run O2` exits **`232`** (O0 vs O2 UB divergence!).
  - Repro 2: `luna check` exits **`0`**; `run O0/O2` exits **`42`** (dereferences dead stack slot `dead`!).

---

## Root Cause & Recommended Fix

In `compiler/fcu_verify/src/memory_effects.rs:5028–5035`, split `ExprView::And(left, right)` and `ExprView::Or(left, right)` out of the sequential binary-op arm and handle them with proper short-circuit CFG branching (matching `If`):

```rust
ExprView::And(left, right) | ExprView::Or(left, right) => {
    self.eval_expr(state, left);
    if !state.diverged {
        let mut rhs_state = state.clone();
        self.eval_expr(&mut rhs_state, right);
        if !rhs_state.diverged {
            state.join_from(&rhs_state);
        }
    }
    DepSet::new()
}
```

Because the short-circuit path (skipping `right`) is always potentially taken unless `left` itself diverged, `state` remains non-diverged when `rhs_state.diverged == true`, and when `!rhs_state.diverged` joining `state.join_from(&rhs_state)` preserves BOTH the pre-`right` dependencies (preventing phantom strong updates) AND any kills/mutations performed by `right`!
