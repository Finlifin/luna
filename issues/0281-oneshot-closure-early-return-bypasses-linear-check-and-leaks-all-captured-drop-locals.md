# Issue 0281: `affine_cleanup` Adds One-Shot Closure Captures to Scope *After* Checking Body — Early `return` Silently Bypasses `Linear` (`E7404`) and Leaks All Captured `Drop` Values

- **Severity**: Sev-0 (100%-safe `Linear` resource obligation bypass with zero `E7404` diagnostics + silent 0-drop resource/memory leak of all unmoved captured `Drop` locals on early `return` inside one-shot closures at both `-O0` and `-O2`)
- **Status**: Resolved on `swarm/fix-verify` (`fcu_verify/src/affine_cleanup.rs`: probe one-shot status before body check and declare captures in `scopes[0]` before early returns)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/affine_cleanup.rs:3073-3111` (`ExprView::Closure` runs `self.check_expr(&mut closure_state, body)` at line 3080 *before* calling `closure_state.declare_in_scope(cap.binding)` at lines 3101–3103)

## Authoritative Specification
- `docs/functions/closures.md` & `docs/resource-management/ownership-and-moves.md`:
  - A one-shot closure takes ownership of all its captures for the single invocation (`ConsumeClosureEnv` nulls the closure's drop-glue slot before executing the body).
  - Therefore, EVERY exit path from a one-shot closure body — including early `return expr;` statements — MUST:
    1. Enforce `Linear` obligation checks (`E7404`) on any captured `Linear` value not consumed along that path; and
    2. Emit cleanup drops for every unmoved / conditionally-moved captured `Drop` value before returning.

## Minimal Self-Contained Repro (`w85_2c_closure_early_return_linear_and_drop_leak.fl`)
```flurry
struct MustUse {
    tag: i32,
}
impl Linear for MustUse {}

struct Track {
    log: *i32,
}
impl Drop for Track {
    fn drop(*self) {
        self.log.*.* = self.log.*.* + 10i32;
    }
}

fn finish_linear(m: MustUse) -> i32 {
    let MustUse { tag } = m;
    return tag;
}

fn consume_track(t: Track) {
    let _ = t;
}

^attrs.compilation.inline_never
fn leak_linear_in_closure(cond: bool) -> i32 {
    let m = MustUse { tag: 7i32 };
    let f = || -> i32 {
        if cond {
            -- Captured `Linear` value `m` is abandoned without consumption! Must fail E7404!
            return 22i32;
        }
        finish_linear(m)
    };
    return f();
}

^attrs.compilation.inline_never
fn leak_drop_in_oneshot_closure(cond: bool) -> i32 {
    var log: i32 = 0i32;
    do {
        let t1 = Track { log: log.ref };
        let t2 = Track { log: log.ref };
        let f = || -> i32 {
            if cond {
                -- Early return inside one-shot closure: ZERO drops emitted for `t1` and `t2`,
                -- and `ConsumeClosureEnv` nulled `f`'s drop glue! Both `t1` and `t2` leak!
                return 20i32;
            }
            consume_track(t1);
            consume_track(t2);
            1i32
        };
        let _ = f();
    };
    return log + 20i32;
}

fn main() -> i32 {
    let a = leak_linear_in_closure(true);
    let b = leak_drop_in_oneshot_closure(true);
    return a + b;
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Expected**:
  - `leak_linear_in_closure` MUST be rejected by `luna check` with `E7404` (linear resource `m` not consumed before `return`).
  - `leak_drop_in_oneshot_closure` MUST drop both `t1` and `t2` on the early `return 20i32;` path (`log == 20`, returning `40`).
- **Actual**: `check_rc=0`, **`O0=42 (22 + 20) | O2=42 (22 + 20)`** — `m: Linear` is silently discarded with ZERO `E7404` errors, AND `log == 0` (BOTH `t1` and `t2` are leaked, 0 drops run)!

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w85_wave25/verify_w85_soundness.py::verify_0281_oneshot_closure_early_return_leaks`:
- Counterexample: `[early_return_taken = True, capture_in_scope_during_body = False, consume_env_nulls_drop_glue = True]` (SAT).
- Fix soundness: `capture_in_scope_during_body == True` proves `leaked_or_linear_bypassed` UNSAT.

## Root Cause Analysis
In `compiler/fcu_verify/src/affine_cleanup.rs:3073-3111`:
1. `check_expr(&mut closure_state, body)` runs at line 3080 while `closure_state.scopes[0]` contains ONLY `parameters` — NOT `captures`!
2. Therefore, when `ExprView::Return` inside `body` unwinds `closure_state.scopes`, it sees NONE of the captured locals `cap.binding`: it emits zero drops for `t1`/`t2` and never checks `self.local_is_linear` on `m`!
3. Only AFTER `check_expr` returns (lines 3101–3109) does `ExprView::Closure` add `cap.binding` to `closure_state.scopes` (helping only the fallthrough exit at line 3111) and emit `CleanupAction::ConsumeClosureEnv` (which nulls `f`'s slot 0 before the body runs, disabling `f`'s outer closure drop glue).

## Recommended Fix
Determine whether the closure is one-shot (captures a `Linear` value or moves any non-`Copy` capture on any reachable path, cf. Issue `0280`) *before* walking `body` (or via a lightweight pre-scan / two-phase check), and declare `cap.binding` in `closure_state.scopes[0]` **before** calling `self.check_expr(&mut closure_state, body)` so every `return` inside the closure body drops unmoved captures and enforces `E7404` on captured `Linear` values.
