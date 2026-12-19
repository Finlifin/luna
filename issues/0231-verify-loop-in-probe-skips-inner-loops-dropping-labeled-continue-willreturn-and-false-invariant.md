# Issue 0231 · `verify_loop` under `in_probe` skips inner loops and drops labeled `continue outer` back-edges -> `P5`/`verified` infinite loop deleted at `-O2` (`willreturn`) & false Houdini `invariant` crashes with trap

- **Severity**: Sev-0 (Soundness Breach — O0-vs-O2 Miscompilation deleting an infinite loop via LLVM `willreturn memory(none)` + false inductive `invariant` eliding runtime checks and accepting 100%-safe `verified fn` div-by-zero trap)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `6c5555a0`. Originally: Open (reproduced on `luna-s1-wave18` / `dev@ba924ba9`)
- **Affected Subsystem**: `compiler/fcu_verify/src/flow_behavior.rs:1790-1810, 1853, 1907, 1990`
- **Authoritative Spec**:
  - `docs/control-flow/basic.md` §标签 (L60, L173): `while:name` + `continue name` transfers control directly to the next iteration of the named outer loop.
  - `docs/program-verification/safety.md` §`verified` (L48-65): loop `invariant` and `decreases` proofs must hold across all reachable loop back-edges.
  - `docs/resource-management/runtime-purity.md` §正式定义 (L25, L188-201): `P5` requires proven finite termination; non-terminating functions must never receive `willreturn` or be deleted.

---

## Root Cause Analysis

When `FlowBehaviorChecker::verify_loop` runs `probe_loop_back_edges` (for Houdini `invariant` induction at [`flow_behavior.rs:1853, 1907`](../compiler/fcu_verify/src/flow_behavior.rs#L1853) and for `decreases` termination at [`flow_behavior.rs:1990`](../compiler/fcu_verify/src/flow_behavior.rs#L1990)), it sets `self.in_probe = true` and walks the outer loop's statements to collect every reachable back-edge (`Continue(outer)` and fallthrough).

However, when `walk_expr` encounters any nested `ExprView::Loop` while `self.in_probe == true`, [`flow_behavior.rs:1790-1810`](../compiler/fcu_verify/src/flow_behavior.rs#L1790-L1810) immediately short-circuits without walking the inner loop body:
```rust
if self.in_probe {
    // Inside an enclosing loop's probe pass: conservatively havoc locals modified by
    // this inner loop so outer loop variants mutated inside an inner loop are never trusted.
    let mut inner_mod = FxHashSet::default();
    let mut inner_addr = FxHashSet::default();
    let mut inner_def = FxHashSet::default();
    scan_expr_locals(self.body, loop_body, &mut inner_mod, &mut inner_addr, &mut inner_def);
    for loc in inner_mod { env.havoc_local(loc); }
    for loc in inner_addr { env.havoc_local(loc); }
    return WalkResult::empty();
}
```
This short-circuit has two fatal soundness flaws whenever the inner loop executes a **labeled `continue outer`** targeting the enclosing loop being probed:
1. **Dropped `continue outer` back-edge (`decreases` bypass -> `willreturn` O2 deletion)**:
   - Because the inner loop body is never walked, `ExprView::Continue(outer)` inside it is NEVER pushed to `frame.continue_envs`!
   - If the inner loop does not modify the outer measure `n`, `inner_mod` doesn't even touch `n`; the probe walks past the inner loop into dead code `n = n - 1`, observes only the unreachable fallthrough back-edge with `n' = snap_n - 1 < snap_n`, and certifies the infinite outer loop as `loop_proven_terminates = true`!
   - Meanwhile, the inner loop's own probe sees `continue outer` terminate the inner path (marking inner fallthrough unreachable so inner `back_edges` is empty -> vacuously proven!).
   - Both loops are certified terminating, the function achieves `verified` + `^attrs.purity.p5` + LLVM `willreturn nounwind memory(none)`, and **`-O2` deletes the infinite loop completely**!
2. **Dropped `continue outer` back-edge (Houdini `invariant` bypass -> check elision + runtime trap)**:
   - Even when the inner loop mutates `d = 0` before `continue outer;`, `probe_loop_back_edges` skips the inner loop (ignoring `continue outer;`), walks into the dead statement `d = 1;` after the inner loop, and proves the **false** loop invariant `invariant d != 0;` as inductive!
   - `flow_elisions` elides both the `invariant d != 0` check and the `100i64 / d` verifier obligation, allowing a 100%-safe `^attrs.purity.p5` `verified fn` to crash with a runtime trap (`SIGILL`) on iteration 2!

---

## Z3 Formal Proof

Script: `tmp/formals/deep-audit/round-84a05d05/w73_wave13/verify_w73_soundness.py` (`proof_0231_in_probe_dropped_continue`)
```text
=== [Proof 0231] verify_loop in_probe Drops Labeled `continue outer` Back-Edges ===
  [probe_loop_back_edges] UNSAT to refute fallthrough => certifies `decreases x` & `invariant d != 0`.
  [actual execution] SAT counterexample: x=1, d=1 -> next (x'=1, d'=0)
  => Soundness breach: infinite loop certified P5/willreturn AND false invariant elides check.
```

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: Infinite Loop Certified `verified` + `P5` -> `-O0` Hangs (`124`), `-O2` Deletes Loop (`7`) (`w73_2a_labeled_continue_inf.fl`)
```flurry
^attrs.purity.p5
pub verified fn inf_labeled_continue(n_in: i64) -> i64
    where requires n_in >= 0i64
{
    var n: i64 = n_in;
    while:outer n > 0i64 {
        decreases n;
        var k: i64 = 1i64;
        while k > 0i64 {
            decreases k;
            k = k - 1i64;
            continue outer;
        }
        n = n - 1i64;
    }
    n
}

pub fn call_inf() -> i32 {
    let _ = inf_labeled_continue(5i64);
    7i32
}

pub fn main() -> i32 {
    call_inf()
}
```
- **Expected**: `luna check` rejects `inf_labeled_continue` with `E7504` (unproven `decreases`) and `E7501` (`P5` requires proven termination); both `-O0` and `-O2` diverge.
- **Actual (`luna-s1-wave18`)**:
  - `luna check`: **`CHECK_RC=0`** (0 diagnostics!)
  - `luna dump --emit llvm --opt-level 2`:
    ```llvm
    ; Function Attrs: mustprogress nofree norecurse nosync nounwind willreturn memory(none)
    define fastcc range(i64 -9223372036854775808, 1) i64 @_FL3FP27_w73_2a_labeled_continue_infN20_inf_labeled_continue...
    define noundef i32 @main() local_unnamed_addr #0 {
      ret i32 7
    }
    ```
  - `-O0` execution: **`O0_RC=124` (hangs indefinitely / timeout)**
  - `-O2` execution: **`O2_RC=7` (LLVM deletes the infinite loop!)**

### Repro 2: False Houdini `invariant d != 0` Certified in `verified` + `P5` -> Runtime Trap (`w73_2b_labeled_continue_inv.fl`)
```flurry
^attrs.purity.p5
pub verified fn false_invariant_div0(x_in: i64) -> i64
    where requires x_in >= 2i64
{
    var x: i64 = x_in;
    var d: i64 = 1i64;
    var acc: i64 = 0i64;
    while:outer x > 0i64 {
        invariant d != 0i64;
        decreases x;
        acc = acc + (100i64 / d);
        var k: i64 = 1i64;
        while k > 0i64 {
            decreases k;
            k = k - 1i64;
            d = 0i64;
            continue outer;
        }
        d = 1i64;
        x = x - 1i64;
    }
    acc
}

pub fn main() -> i32 {
    let r = false_invariant_div0(2i64);
    if r == 0i64 { 0i32 } else { 7i32 }
}
```
- **Expected**: `luna check` rejects `invariant d != 0i64` and `decreases x` with `E7504`, `100i64 / d` with `E7503`, and `P5` with `E7501`.
- **Actual (`luna-s1-wave18`)**:
  - `luna check`: **`CHECK_RC=0`** (0 diagnostics — `invariant d != 0i64` and `decreases x` both marked elided in `flow_elisions`!)
  - `-O0` & `-O2` execution: **`O0_RC=132 (SIGILL core dump) | O2_RC=132 (SIGILL core dump)`**.

---

## Recommended Fix

In `compiler/fcu_verify/src/flow_behavior.rs` (`verify_loop`, lines 1790-1810):
- When `self.in_probe == true`:
  1. Havoc all locals modified/addr-taken by the inner loop (`inner_mod`, `inner_addr`), as currently done.
  2. Check whether `loop_body` contains `Continue(target)` for ANY enclosing loop currently on `self.loop_stack` (using `expr_may_continue_loop(self.body, loop_body, frame.identity)`):
     - Either push the havoc'd `env` directly into `frame.continue_envs` for every enclosing `frame` targeted by a `Continue(frame.identity)` inside `loop_body` (conservatively sound, since any iteration of the inner loop could jump back to `frame.identity` in a havoc'd state!),
     - Or walk `loop_body` once under the havoc'd `env` with a fresh inner `LoopFlowFrame` so exact `Continue(outer)` environments are collected into `frame.continue_envs` (and join `env` with inner `break_envs` for the post-inner-loop state).
  3. Similarly check if `loop_body` contains `Break(outer)` targeting an enclosing loop so post-loop environments remain sound if `break outer` is reachable.
