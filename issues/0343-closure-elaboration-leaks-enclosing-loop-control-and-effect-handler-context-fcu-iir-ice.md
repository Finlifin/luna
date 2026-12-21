# Issue 0343 · `elaborate_closure_expr` fails to isolate enclosing `elab.control` and `elab.effects`, accepting `break`/`continue`/`resume` inside closures during `luna check` and crashing `fcu_iir`

- **Severity**: Sev-1 (Elaborator false accept + `fcu_iir` backend ICE on both `-O0` and `-O2`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `e8c9a978`. Originally: Open (reproduced on `luna-s1-astra4` / `dev@f9e2bf73`)
- **Affected Subsystem**: `compiler/fcu_elab/src/exprs.rs:20227-20237` (`elaborate_closure_expr`)
- **Authoritative Spec**:
  - `docs/control-flow/basic.md` & `docs/algebraic-effect-and-delimited-continuation/index.md`: `break` / `continue` target only lexically enclosing loops within the same function/closure body, and `resume` is valid only directly inside the body of an algebraic effect handler arm (not across a deferred closure boundary).
  - Note: Distinct from Issue `0233` (which is a `fcu_verify::flow_behavior` verifier false-reject on valid closures containing `return` or their own loops). Here, `fcu_elab` fails to isolate `elab.control` and `elab.effects` when elaborating a closure body, causing invalid closures to pass `luna check` and crash `fcu_iir`.

---

## Root Cause Analysis

In [`compiler/fcu_elab/src/exprs.rs:20227-20237`](../compiler/fcu_elab/src/exprs.rs#L20227-L20237), `elaborate_closure_expr` saves and restores `elab.uninit_locals` and `elab.expected_return_ty`, **but does NOT save/clear `elab.control` or `elab.effects`**:

```rust
let uninit_before_closure = elab.uninit_locals.clone();
let saved_expected_return = std::mem::replace(&mut elab.expected_return_ty, ret_exp);
let body_res = if !body_id.is_none() {
    elaborate_expr(exec, elab, file, file.body(body_id).value, ret_exp)
} else {
    let t = ret_exp.unwrap_or(TypeRef::from_closed(TermId::VOID));
    Ok((elab.body.emit_unit(t, range), t))
};
elab.expected_return_ty = saved_expected_return;
elab.uninit_locals = uninit_before_closure;
```

Because `elab.control` still contains the enclosing function's active `while`/`loop`/`for` `ControlFrame`s and `elab.effects` still contains the enclosing function's active `EffectFrame`s (`exprs.rs:3350` checks `if elab.effects.is_empty()`):
1. `break;` or `continue;` inside a closure defined inside an outer loop resolves to the enclosing loop's label ID (with `Never` type, unifying with any closure return type such as `*i32`), passing `luna check` (`CHECK=0`) and then crashing `fcu_iir` with `(iir-error invalid-loop-target ...)`.
2. `resume x` inside a closure defined inside an effect handler arm sees the enclosing `EffectFrame` on `elab.effects`, emits `ExprKind::EffectResume` inside the closure body, passes `luna check` (`CHECK=0`), and crashes `fcu_iir` with `(iir-error unverified-effect-obligation ... "EffectResume is only valid inside an EffectHandle arm")`.

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: `break;` Inside a Closure Inside a Loop (`w100_6d_closure_in_loop_break.fl`)
```flurry
fn main() -> i32 {
    var i: i32 = 0;
    while i < 1 {
        let f = || -> *i32 { break; };
        let p = f();
        return p.*;
    }
    0
}
```
- **Expected**: Compile-time error during `luna check` (`break` outside of loop inside closure).
- **Actual (`luna-s1-perf2`)**:
  - `luna check`: **exit 0** (silently accepted!)
  - `luna build --opt-level 0` & `--opt-level 2`:
    ```text
    luna: error: fcu_iir lowering failed for `w100_6d_closure_in_loop_break.main`: (iir-error invalid-loop-target (inst 10) (label 1))
    ```

### Repro 2: `resume x` Inside a Closure Inside an Effect Handler Arm (`w100_6e_closure_in_handler_resume.fl`)
```flurry
effect ask(x: i32, catch k: Continuation) -> i32;

fn body() -> #ask i32 {
    ask(1)#
}

pub fn main() -> i32 {
    body()# {
        ask(x, _k) => {
            let f = || -> *i32 {
                resume x
            };
            let p: *i32 = f();
            p.*
        }
    }
}
```
- **Expected**: Compile-time error during `luna check` (`E2244`: `resume` is only valid directly inside an effect handler arm).
- **Actual (`luna-s1-perf2`)**:
  - `luna check`: **exit 0** (silently accepted!)
  - `luna build --opt-level 0` & `--opt-level 2`:
    ```text
    luna: error: fcu_iir lowering failed for `w100_6e_closure_in_handler_resume.main`: (iir-error unverified-effect-obligation (inst 3) "EffectResume is only valid inside an EffectHandle arm")
    ```

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w100_wave40/verify_w100_soundness.py`:
- `0343-A`: **SAT** witness (`outer_has_loop=True, closure_has_local_loop=False => elab_accepts_break=True, iir_accepts_break=False`, and symmetrically for `resume`); **UNSAT** when `elaborate_closure_expr` isolates `elab.control` and `elab.effects`.

---

## Recommended Fix

In `compiler/fcu_elab/src/exprs.rs:20227-20237` (`elaborate_closure_expr`), save and swap both `elab.control` and `elab.effects` with empty `Vec`s across the closure body elaboration (and restore them immediately afterward):
```rust
let saved_control = std::mem::take(&mut elab.control);
let saved_effects = std::mem::take(&mut elab.effects);
// ... elaborate closure body ...
elab.effects = saved_effects;
elab.control = saved_control;
```
