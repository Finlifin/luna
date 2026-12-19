# Issue 0276: `flow_behavior` `scan_expr_locals` Omits Embedded Pattern Expressions (`PatView::Then` / `PatView::Guard`), Breaking `WritePtr` Havoc, Loop Invariants, and Handler Havoc

- **Severity**: Sev-0 (Unsound arithmetic / reachability proving in `flow_behavior`: statically elides `assumes` and `assumes false` runtime traps across `WritePtr`, `while` loops, and `EffectHandle` blocks)
- **Status**: Resolved on `swarm/fix-verify` (`fcu_verify/src/flow_behavior.rs`: `push_pattern_exprs` wired into `visit_flow_exprs`, `expr_may_continue_loop`, and `EffectHandle` arm scan/walk)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/flow_behavior.rs:338-440` (`scan_expr_locals` does not traverse embedded pattern expressions inside `Match`, `LetPattern`, or `EffectHandle`)
  - Consumers broken by the incomplete local sets:
    - `flow_behavior.rs:1219` (function-wide `self.address_taken` used by `havoc_address_taken` on `WritePtr` / `Call`)
    - `flow_behavior.rs:1945` (`verify_loop` `loop_modified` set determining which locals stay loop-invariant)
    - `flow_behavior.rs:3298-3324` (`EffectHandle` `handler_mod_set` / `comp_mod_set`)

## Authoritative Specification
- `docs/resource-management/contracts-and-verification.md` & `docs/control-flow/pattern-matching/index.md`:
  - `assumes cond;` may only be elided when `cond` is soundly proved true on every reachable path.
  - Any local whose address is taken (`x.ref`) or which is mutated inside a loop or effect handler — including inside computed `PatView::Then` (`_ and expr is pat`) or nested `PatView::Guard` (`(p if cond)`) expressions — MUST be included in `address_taken`, `loop_modified`, and `handler_mod_set`.

## Minimal Self-Contained Repro (`w84_5b_scan_expr_locals_all_three.fl`)
```flurry
effect ping(v: u64) -> void;

^attrs.compilation.inline_never
fn test1_writeptr_hidden_addr() -> i32 {
    var x: i64 = 1i64;
    var dummy: i64 = 0i64;
    var p: *i64 = dummy.ref;
    let _ = 1u64 match {
        _ and do { p = x.ref; true } is _ => 0i32,
    };
    p.* = 99i64;
    assumes x == 1i64;
    if x == 99i64 {
        assumes false;
        return 10;
    }
    return 1;
}

^attrs.compilation.inline_never
fn test2_loop_hidden_mutation() -> i32 {
    var x: i64 = 1i64;
    var i: i64 = 0i64;
    while i < 2i64 {
        if i == 1i64 {
            assumes x == 1i64;
            if x == 99i64 {
                assumes false;
            }
        }
        let _ = 1u64 match {
            _ and do { x = 99i64; true } is _ => 0i32,
        };
        i = i + 1i64;
    }
    return 15;
}

^attrs.compilation.inline_never
fn test3_handler_pattern_mutation() -> i32 {
    var x: i64 = 1i64;
    let res: i32 = do {
        ping(1u64);
        assumes x == 1i64;
        if x == 99i64 {
            assumes false;
            17
        } else {
            1
        }
    }# {
        ping(_ and do { x = 99i64; true } is _) => {
            resume(());
        },
        ping(_) => {
            resume(());
        },
    };
    return res;
}

fn main() -> i32 {
    let a = test1_writeptr_hidden_addr();
    let b = test2_loop_hidden_mutation();
    let c = test3_handler_pattern_mutation();
    return a + b + c;
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Expected**: Every one of `test1_writeptr_hidden_addr`, `test2_loop_hidden_mutation`, and `test3_handler_pattern_mutation` MUST trap at runtime (`SIGILL`, exit code `132`) because `x == 99i64` violates `assumes x == 1i64;` and `assumes false;`.
- **Actual**: `check_rc=0`, **`O0=42 (10 + 15 + 17) | O2=42 (10 + 15 + 17)`** — all three functions statically elide BOTH `assumes x == 1i64;` AND `assumes false;` on reachable runtime paths where `x == 99i64`!

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w84_wave24/verify_w84_soundness.py::verify_0276_scan_expr_locals_pattern_exprs`:
- Counterexample: `[x_init = 1, x_runtime = 99, mutated_in_pat_expr = True, scanner_visits_pat_expr = False]` (SAT).
- Fix soundness: `scanner_visits_pat_expr == True` proves stale assumption elision UNSAT.

## Root Cause Analysis
`scan_expr_locals` (`compiler/fcu_verify/src/flow_behavior.rs:338-440`) handles:
- `ExprView::LetPattern`: pushes `value`, `guard`, `otherwise` — omits `pattern`.
- `ExprView::Match`: pushes `value`, `arm.guard`, `arm.body` — omits `arm.pattern`.
- `ExprView::EffectHandle`: pushes `computation`, `arm.guard`, `arm.body` — omits `arm.pattern`.

As a result, any `AddressOf(x)`, `AssignLocal(x, ...)`, `AssignPlace`, or `BitAssign` inside a `PatView::Then` or `PatView::Guard` is completely invisible to:
1. `self.address_taken` (`line 1219`): `WritePtr` (`p.* = 99i64`) calls `havoc_address_taken(env)` which never havocs `x`.
2. `verify_loop` (`line 1945`): `x` is omitted from `loop_modified`, so the loop verifier seeds `x == 1i64` as loop-invariant on iteration 2.
3. `EffectHandle` (`line 3298`): `x` is omitted from `handler_mod_set`, so `ping(1u64)` inside `computation` never havocs `x`.

*(Note: distinct from Issue `0267`, which concerns `walk_expr` on `LetPattern`; `w84_5b` uses `Match` and `EffectHandle` where `walk_expr` already calls `walk_pattern_exprs`, proving the bug lies strictly in `scan_expr_locals`.)*

## Recommended Fix
Add a `push_pattern_exprs(body, pat, &mut stack)` helper that recursively visits `PatView::Then { first, value, next }`, `PatView::Guard { pattern, condition }`, and all compound pattern children, and invoke it in `scan_expr_locals` for `ExprView::LetPattern`, `ExprView::Match`, and `ExprView::EffectHandle`.
