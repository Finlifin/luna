# Issue 0128: HOF Closure Parameter Mutating Pointer Argument (`0101` Defect B) Still Bypasses `E7302` on `luna-s1-w5` — Live Safe `Vec` Heap UAF (`O0/O2=88`)

- **Severity**: Sev-0 (100% Safe Heap Use-After-Free Still Reproducible on `sound/fixes@99431fc7` / `luna-s1-w5`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `sound/fixes@99431fc7` / `luna-s1-w5` + `library-s1-w5`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs` (summary generation / call-site application for higher-order functions `fn run(v: *Vec<i32>, f: %c fn(*Vec<i32>)) { f(v); }` passing a pointer parameter `v` into an impure closure parameter `f`)

## Authoritative `docs/` Citation

- [`docs/memory/reachability.md`](../docs/memory/reachability.md): Passing a mutable pointer `v.ref` to a helper function that invokes an arbitrary impure callback `f(v)` may reallocate or kill `v`'s backing buffer, so any live view (`sl = v.as_slice()`) derived from `v` prior to the call MUST be invalidated (`E7302`).

## Minimal Self-Contained Repro (`so_0101_live_uaf.fl`)

```flurry
use std.collections.Vec;

fn run(v: *Vec<i32>, f: %c fn(*Vec<i32>))
where
    c: Type.vars.Closure,
{
    f(v);
}

pub fn main() -> i32 {
    var v = Vec<i32>.new();
    v.push(11);
    let sl = v.as_slice();
    run(v.ref, |vp: *Vec<i32>| {
        var i: i32 = 0;
        while i < 64 {
            vp.push(i);
            i = i + 1;
        }
    });
    var decoy = Vec<i32>.new();
    decoy.push(88); decoy.push(88); decoy.push(88); decoy.push(88);
    -- Reads 88 from reclaimed freed Vec heap buffer!
    sl[0usize].*
}
```

## Expected vs Actual Output

Commands executed with `tmp/formals/deep-audit/luna-current` (`sound/fixes@99431fc7` / `luna-s1-w5`, `--sysroot tmp/formals/deep-audit/library-s1-w5`):
```bash
tmp/formals/deep-audit/luna-current check tmp/formals/deep-audit/round-84a05d05/w25/so_0101_live_uaf.fl --sysroot tmp/formals/deep-audit/library-s1-w5 --cache-dir tmp/formals/deep-audit/cache-s1-w5
tmp/formals/deep-audit/luna-current build ... --opt-level 0 / --opt-level 2
```
- **Expected**: `luna check` MUST fail with `[E7302]` (`use of invalidated memory view: backing storage of local 'v' may have been reallocated or killed`).
- **Actual**:
  - **`luna check` exits 0 (FALSE ACCEPT!)**
  - **`SO0101_O0=88`**, **`SO0101_O2=88`** (live safe heap UAF reading `88` from reclaimed freed `Vec<i32>` buffer!).

## Formal Z3 Proof

Verified via `python3 tmp/formals/deep-audit/round-84a05d05/verify_w25_soundness.py` (`[PASS 2]`):
- `sl_ig(0) == summary_v_ig(0) ∧ actual_v_ig(1) != sl_ig(0)` is SAT.

## Root Cause Analysis

When `fcu_verify` analyzes `fn run(v: *Vec<i32>, f: %c fn(*Vec<i32>)) { f(v); }`:
- `f(v)` is an indirect call to an impure closure parameter `f` receiving pointer parameter `v` (`Param(0)`).
- While Wave 5 fixed direct `call_indirect` / local closure capture invalidation and `Atomic.fetch_update` (`#145`), `run`'s exported `FnVerificationSummary` does **not** record a `kill` / `interior_generation` invalidation on `Param(0)` (`v`) when `Param(0)` is passed as an argument to an impure opaque callable parameter `f` (nor does the call site `run(v.ref, |vp| { vp.push(...); })` propagate the closure argument's `kill(vp.buffer())` onto `v.ref`)!
- Consequently, at `main`'s call site `run(v.ref, ...)`, `v`'s `interior_generation` is never bumped, leaving `sl = v.as_slice()` falsely valid after `v` has been reallocated!

## Recommended Fix

In `compiler/fcu_verify/src/memory_effects.rs`:
1. Inside `eval_call` for an indirect call `f(arg_0, ...)` where `f` is non-`pure` (NOT `pure fn` / `%c pure fn`): for every pointer/view argument `arg_k` whose `ResourceOrigin` is `Param(p)`, record an interior-kill / `kill` on `Param(p)` in `self.output` (`FnVerificationSummary`), so any caller passing `v.ref` to `run(v.ref, impure_cb)` automatically bumps `v`'s `interior_generation`!
2. Note: `pure` callbacks (such as `Iterator.filter(pred: %c pure fn(*T) -> bool)` or `Peekable.next_if(pred: %c pure fn(*T) -> bool)`) cannot mutate/reallocate through `arg_k` and thus remain exempt — zero false positives on pure predicates!
