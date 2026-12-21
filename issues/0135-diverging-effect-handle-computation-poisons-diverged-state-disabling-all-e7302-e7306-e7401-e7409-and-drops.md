# Issue 0135: Diverging `EffectHandle` Computation Poisons `state.diverged = true` in Both `memory_effects` and `affine_cleanup`, Universally Disabling `E7302`/`E7306`/`E7401`/`E7409`/`Drop` and Bypassing `0095`

- **Severity**: **Sev-0 (Catastrophic Universal Soundness Kill-Switch — Safe UAF, Double-Move/Double-Free, Stack Escape, `Linear` Leak, Silent `Drop` Elision, and Second-Order `0095` `SIGILL`)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` on `sound/fixes@f43fa7a2` (`luna-s1-w6`, `--sysroot library-s1-w6`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs` (`ExprView::EffectHandle`, L5839–6028)
  - `compiler/fcu_verify/src/affine_cleanup.rs` (`ExprView::EffectHandle`, L2824–2950)

## Authoritative `docs/` Citations
- `docs/algebraic-effect-and-delimited-continuation/index.md` & `docs/resource-management/memory-effects.md`: A `Capturing` effect handler intercepts an effect performed inside `computation` and may abort the remainder of `computation`, returning normally from the handler expression even when `computation`'s fallthrough tail diverges (`runtime_abort()`, `return`, infinite loop). Therefore, code following an `EffectHandle` is reachable whenever EITHER `computation` OR any `Capturing` handler arm can return normally.
- `docs/resource-management/index.md` & `docs/resource-management/drop-elaboration.md`: Every reachable statement MUST be checked for affine move safety (`E7401`), `Linear` consumption (`E7409`), memory-view validity (`E7302`), stack-address escape (`E7306`), and scope-exit `Drop` elaboration.

## Summary
When a `do { ... }# { ... }` `EffectHandle` has a `computation` whose fallthrough path diverges (e.g. `let d: i32 = builtin.control.runtime_abort(); d`), evaluating `computation` sets `state.diverged = true` in **both** `memory_effects.rs:5839` and `affine_cleanup.rs:2830`. Although a `Capturing` handler arm (`escape_op(k) => { let _ = k; 0 }` or `pause(k) => k`) intercepts the effect before the divergence and returns normally (`arm_state.diverged == false`), **neither verifier clears `state.diverged` (nor joins `arm_state` back into `state`)**!

Consequently, a single 5-line `EffectHandle` block permanently sets `state.diverged = true` for the **entire remainder of the enclosing function**, completely disabling EVERY safety verifier in `fcu_verify` and skipping ALL implicit `Drop` glue for subsequent locals:
1. **Universal `E7302` + `E7401` bypass (live heap UAF)**: double-moving `Box<i32>`, explicitly freeing `b1`, and reading `p.*` passes `luna check` (exit 0) and reads reclaimed heap sentinel **`88`** at both `-O0` and `-O2`!
2. **Universal `E7306` stack-escape bypass**: returning `local.ref` (`*i32`) from a function passes `luna check` (exit 0) and reads clobbered stack garbage (**`O0=156 | O2=42`**)!
3. **Universal `E7409` `Linear` leak + silent `Drop` elision**: declaring a `Linear` resource and never consuming it passes `luna check` (exit 0), and all locals declared after the `EffectHandle` receive zero `ScopeExitDrop` cleanup sites!
4. **Second-order `0095` dead-frame `Continuation` escape (`SIGILL`)**: returning `k` directly from `pause(k) => k` in both nested-handler (`so095b_direct_resume_crash.fl`) and single-handler (`so095d_single_direct_crash.fl`) functions skips `verify_return_deps` (`memory_effects.rs:10211: if !state.diverged`) and crashes with **`SIGILL` (`-4`)** at both `-O0` and `-O2`!

## Minimal Self-Contained Repros

### Repro 1: Universal `E7302` + `E7401` Safe Heap UAF (`so095_universal_bypass_live_uaf.fl`)
```flurry
use std.prelude.*;
effect escape_op(catch k: builtin.Continuation) -> i32;

fn main() -> i32 {
    let _ = do {
        let _ = escape_op()#;
        let d: i32 = builtin.control.runtime_abort();
        d
    }# {
        escape_op(k) => {
            let _ = k;
            0
        },
    };
    -- Both memory_effects AND affine_cleanup think state.diverged == true here!
    let b = Box<i32>.new(10);
    let p = b.as_ptr();
    let b1 = b;
    let b2 = b;
    builtin.mem.drop(b1);
    let s1 = Box<i32>.new(88);
    let s2 = Box<i32>.new(88);
    let s3 = Box<i32>.new(88);
    let s4 = Box<i32>.new(88);
    let got = p.*;
    let _ = s1.as_ptr().* + s2.as_ptr().* + s3.as_ptr().* + s4.as_ptr().* + b2.as_ptr().*;
    got
}
```

### Repro 2: Universal `E7306` Stack Escape (`so095_diverging_comp_disables_e7306_stack_ptr.fl`)
```flurry
effect escape_op(catch k: builtin.Continuation) -> i32;

fn dangling() -> *i32 {
    let _ = do {
        let _ = escape_op()#;
        let d: i32 = builtin.control.runtime_abort();
        d
    }# {
        escape_op(k) => {
            let _ = k;
            0
        },
    };
    var local: i32 = 42;
    local.ref
}

fn clobber(n: i32) -> i32 {
    var buf = [99, 99, 99, 99, 99, 99, 99, 99];
    if n <= 0 { buf[0usize].* } else { clobber(n - 1) + buf[7usize].* }
}

fn main() -> i32 {
    let p = dangling();
    let _ = clobber(8);
    p.*
}
```

### Repro 3: Universal `E7409` `Linear` Leak + Double Move (`so095_diverging_comp_disables_linear_and_double_move.fl`)
```flurry
use std.prelude.*;
effect escape_op(catch k: builtin.Continuation) -> i32;

struct Ticket { v: i32 }
impl Linear for Ticket {}

fn main() -> i32 {
    let _ = do {
        let _ = escape_op()#;
        let d: i32 = builtin.control.runtime_abort();
        d
    }# {
        escape_op(k) => {
            let _ = k;
            0
        },
    };
    let t = Ticket { v: 1 };
    let b = Box<i32>.new(10);
    let b1 = b;
    let b2 = b;
    b1.as_ptr().* + b2.as_ptr().*
}
```

### Repro 4: Second-Order `0095` Dead-Frame Continuation Escape -> `SIGILL` (`so095b_direct_resume_crash.fl`)
```flurry
effect get_local() -> i32;
effect pause(catch k: builtin.Continuation) -> i32;

fn worker() -> #[pause, get_local] i32 {
    let x = pause()#;
    x + get_local()#
}

fn steal() -> builtin.Continuation {
    var local: i32 = 42;
    do {
        do {
            let _ = worker();
            let d: builtin.Continuation = builtin.control.runtime_abort();
            d
        }# {
            pause(k) => k,
        }
    }# {
        get_local() => local,
    }
}

fn clobber(n: i32) -> i32 {
    var buf = [n, n + 1, n + 2, n + 3, n + 4, n + 5, n + 6, n + 7];
    if n <= 0 { buf[0usize].* } else { clobber(n - 1) + buf[7usize].* }
}

pub fn main() -> i32 {
    let k = steal();
    let _ = clobber(16);
    var arg: i32 = 10;
    var out: i32 = 0;
    let _ = unsafe {
        k.resume_raw(builtin.mem.ptr_addr(arg.ref), builtin.mem.ptr_addr(out.ref))
    };
    out
}
```

## Exact Expected vs Actual Output
Commands run against `tmp/formals/deep-audit/luna-current` (`luna-s1-w6`, `sound/fixes@f43fa7a2`) with `--sysroot tmp/formals/deep-audit/library-s1-w6 --cache-dir tmp/formals/deep-audit/cache-s1-w6`:

| Repro | Expected | Actual `check` | Actual `-O0` run | Actual `-O2` run |
|---|---|---|---|---|
| `so095_universal_bypass_live_uaf.fl` | `E7401` + `E7302` | **exit 0** | **exit 88** (reclaimed heap UAF) | **exit 88** |
| `so095_diverging_comp_disables_e7306_stack_ptr.fl` | `E7306` | **exit 0** | **exit 156** (clobbered stack!) | **exit 42** |
| `so095_diverging_comp_disables_linear_and_double_move.fl` | `E7409` + `E7401` | **exit 0** | **exit 20** (leaked `Linear`, double-move!) | **exit 20** |
| `so095b_direct_resume_crash.fl` | `E7306` (`0095`) | **exit 0** | **exit -4 (`SIGILL`)** | **exit -4 (`SIGILL`)** |
| `so095d_single_direct_crash.fl` | `E7306` (`0095`) | **exit 0** | **exit -4 (`SIGILL`)** | **exit -4 (`SIGILL`)** |

## Formal Verification (Z3)
Modeled in `tmp/formals/deep-audit/round-84a05d05/w29/verify_w29_soundness.py`:
- `0135 Diverging computation + returning capturing arm disables all checks`: **SAT**.
- `0135 Fixed diverged join (comp_diverges && all_capturing_arms_diverge)`: **UNSAT**.

## Root Cause & Recommended Fix
In BOTH `compiler/fcu_verify/src/memory_effects.rs` (`ExprView::EffectHandle`, L5839–6028) AND `compiler/fcu_verify/src/affine_cleanup.rs` (`ExprView::EffectHandle`, L2824–2950):
1. Track `any_capturing_arm_returns = false` across all `EffectAbi::Capturing` handler arms (set to `true` whenever `!arm_state.diverged`).
2. After the `EffectHandle` arms complete:
   - If `state.diverged && any_capturing_arm_returns`: reset `state.diverged = false`!
   - In `affine_cleanup.rs`, when `state.diverged` was `true` (computation diverged) and `any_capturing_arm_returns` is `true`, merge/restore `state` from the non-diverging capturing arm states (or `pre_comp_state` joined with arm states) so outer locals moved before `runtime_abort()` vs alive when the capturing arm returned are conservatively tracked (including drop flags if moved on some path before the effect!).
   - In `memory_effects.rs`, likewise ensure `state.diverged = state.diverged && !any_capturing_arm_returns` so `verify_return_deps` (`L10211`) and all post-handle statements run normally.
