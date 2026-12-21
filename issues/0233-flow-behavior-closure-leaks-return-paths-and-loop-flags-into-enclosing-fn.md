# Issue 0233 · `flow_behavior` `ExprView::Closure` leaks closure `return_paths` and `has_unbounded_loop` into enclosing function, causing false `E7504`/`E7501` rejects

- **Severity**: Sev-1 (Verifier False Reject — valid `verified fn` and `^attrs.purity.p5` functions rejected whenever they construct a closure containing `return` or a loop)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `64f4e8ca`. Originally: Open (reproduced on `luna-s1-wave18` / `dev@ba924ba9`)
- **Affected Subsystem**: `compiler/fcu_verify/src/flow_behavior.rs:2358-2368, 3268-3280`
- **Authoritative Spec**:
  - `docs/resource-management/runtime-purity.md` §不同使用位置的保证 (L135): "回调／闭包 | 构造、调用、销毁分别求摘要" — constructing a closure is distinct from calling it; the closure's own `return` and loop termination belong to the closure's body, NOT the enclosing function's return paths or termination!

---

## Root Cause Analysis

In [`compiler/fcu_verify/src/flow_behavior.rs:3268-3280`](../compiler/fcu_verify/src/flow_behavior.rs#L3268-L3280), `FlowBehaviorChecker::walk_expr` walks `ExprView::Closure` using a fresh `closure_env`, **but shares all mutable function-level accumulator fields on `self`**:
```rust
ExprView::Closure { body, captures, .. } => {
    for cap in captures.iter() {
        self.walk_expr(env, cap.initializer);
    }
    let mut closure_env = ArithEnv::new();
    for (i, meta) in self.body.locals.iter().enumerate() {
        if let Some(dom) = primitive_int_domain(self.pt.fcu, meta.ty.core) {
            closure_env.seed_local_type(LocalIdx::new(i as u32), dom);
        }
    }
    self.walk_expr(&mut closure_env, body);
    WalkResult::empty()
}
```
Because `self.return_paths`, `self.has_unbounded_loop`, `self.has_self_recursion`, `self.has_unproven_self_recursion`, `self.clears_no_trap`, `self.has_volatile_access`, and `self.loop_stack` are **NOT saved/isolated** across the closure body walk:
1. Any `return expr;` inside the closure executes [`flow_behavior.rs:2363`](../compiler/fcu_verify/src/flow_behavior.rs#L2363) (`self.return_paths.push((env.clone(), res.arith))`), **polluting the enclosing function's `return_paths` with the closure's return value**! When the enclosing function checks `ensures`, it tests the enclosing function's postcondition against the closure's return value (false `E7504`)!
2. Any unbounded loop inside a constructed (even uncalled!) closure sets `self.has_unbounded_loop = true` on the **enclosing function**, causing valid `^attrs.purity.p5` functions that merely construct/return a closure to fail with `E7501`!

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: Closure `return -5i64;` Falsely Refutes Enclosing Function's `ensures r > 0i64` (`w73_3_closure_ret.fl`)
```flurry
pub verified fn closure_pollutes_ensures() -> r: i64
    where ensures r > 0i64
{
    let g = |x: i64| -> i64 {
        if x < 0i64 {
            return -5i64;
        }
        1i64
    };
    let _ = g;
    42i64
}

pub fn main() -> i32 {
    let r = closure_pollutes_ensures();
    if r == 42i64 { 0i32 } else { 1i32 }
}
```
- **Expected**: `luna check` succeeds (`closure_pollutes_ensures` unconditionally returns `42i64 > 0`).
- **Actual (`luna-s1-wave18`)**:
  ```text
  [E7504] Error: postcondition (`ensures`) statically evaluates to false
     ╭─[ w73_3_closure_ret.fl:4:19 ]
     │
   4 │     where ensures r > 0i64
     │                   ────┬───
     │                       ╰───── postcondition (`ensures`) statically evaluates to false
  ───╯
  ```

### Repro 2: Constructing an Uncalled Closure with a Loop Falsely Rejects `^attrs.purity.p5` (`w73_15_closure_loop.fl`)
```flurry
^attrs.purity.p5
pub verified fn returns_diverging_closure() -> i64 {
    let _g = |n: i64| -> i64 {
        while n > 0i64 {
            let _ = n;
        }
        0i64
    };
    42i64
}
```
- **Expected**: Constructing `_g` terminates in O(1) without calling `_g`; `returns_diverging_closure` achieves `P5` per `docs/resource-management/runtime-purity.md:135`.
- **Actual (`luna-s1-wave18`)**:
  ```text
  [E7501] Error: function declared `P5` purity (`^attrs.purity`) only achieves `P4`: P5 total purity requires proven termination (no unbounded loop or recursion)
  ```

---

## Recommended Fix

In `compiler/fcu_verify/src/flow_behavior.rs` (`ExprView::Closure`, lines 3268-3280):
- Save and restore (isolate) all enclosing-function control/summary accumulators around `self.walk_expr(&mut closure_env, body)`:
  - `self.return_paths` (swap with fresh empty `Vec`)
  - `self.loop_stack` (swap with fresh empty `Vec`)
  - `self.has_unbounded_loop`, `self.has_self_recursion`, `self.has_unproven_self_recursion`, `self.clears_no_trap`, `self.has_volatile_access`, `self.has_unproven_assume`
  - `self.self_dec_param_measures`, `self.self_dec_entry_measures`
- Verify the closure body's own obligations (e.g., `asserts`, div-by-zero, `text_return` escape) cleanly without contaminating the enclosing function's return paths or construction-time termination/purity summary.
