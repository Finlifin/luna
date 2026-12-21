# Issue 0277: `inline_effects` Tree Walkers Omit Embedded Pattern Expressions (`PatView::Then` / `PatView::Guard`), Hijacking Caller `return`, Skipping Caller `Drop`, Crashing LLVM Verifier, and Deleting Live Handlers

- **Severity**: Sev-0 (Silent miscompilation hijacking caller `return` & leaking caller `Drop` resources, pre-opt LLVM module verifier crash on mismatched return types, and deleted `inline effect` handler `SIGSEGV`)
- **Status**: Resolved (added `visit_pat_expr_insts` and `rewrite_pat_exprs` across `inst_tree_contains_return`, `inst_tree_contains_resume`, `is_handler_closed`, `collect_bound_locals_and_loops`, `rewrite_children`, `rewrite_tree`, `eliminate_handlers_requests`, and `inline_request_with_handler`)
- **Affected Subsystem**:
  - `compiler/fcu_iir/src/inline_effects.rs:610, 3237-3257` (`inst_tree_contains_return` uses `visit_inst_children`, omitting `PatView::Then` / `PatView::Guard`)
  - `compiler/fcu_iir/src/inline_effects.rs:948, 3259-3282` (`inst_tree_contains_resume` omits `arm.guard` and embedded pattern expressions)
  - `compiler/fcu_iir/src/inline_effects.rs:520, 841, 3355-3415` (`is_handler_closed`, `eliminate_handler_requests`, `collect_bound_locals_and_loops`, and `visit_inst_children` omit embedded pattern expressions)

## Authoritative Specification
- `docs/algebraic-effect-and-delimited-continuation/effect-abi.md` & `docs/compilation/iir-and-codegen.md`:
  - `inline effect` specialization/inlining is a semantics-preserving optimization pass: an inlined callee's `return expr;` MUST return from the callee into the call-site result slot (never from the enclosing caller, never skipping caller `Drop` scopes, and never producing mismatched LLVM `ret` types), and an `EffectHandle` MUST NEVER be deleted while any reachable `EffectRequest` remains unrewritten inside its computation (including inside `PatView::Then` / `PatView::Guard`).

## Minimal Self-Contained Repros

### Repro A — Inlined Callee `return` Inside `PatView::Then` Hijacks Caller Return & Skips Caller `Drop` (`w84_7c_inline_effects_only_pattern_return.fl`)
```flurry
inline effect ping() -> i32;

struct Track {
    log: *i32,
}
impl Drop for Track {
    fn drop(*self) {
        self.log.*.* = self.log.*.* + 100i32;
    }
}

fn effectful_helper() -> #[ping] i32 {
    let v = ping();
    let _ = v match {
        _ and do { return 7i32; true } is _ => 0i32,
    };
    99i32
}

^attrs.compilation.inline_never
fn caller_with_drop(log: *i32) -> i32 {
    let _t = Track { log: log };
    let r: i32 = do {
        let a = effectful_helper();
        a + 35i32
    }# {
        ping() => resume(1i32),
    };
    r
}

fn main() -> i32 {
    var log: i32 = 0i32;
    let r = caller_with_drop(log.ref);
    -- Expected: r == 42, log == 100 -> 142
    return r + log;
}
```

### Repro B — Mismatched Caller Return Type Crashes LLVM Pre-Opt Verifier (`w84_7e_inline_effects_type_mismatch_return.fl`)
```flurry
inline effect ping() -> i32;

struct Pair {
    a: u64,
    b: u64,
}

fn effectful_helper() -> #[ping] i32 {
    let v = ping();
    let _ = v match {
        _ and do { return 7i32; true } is _ => 0i32,
    };
    99i32
}

^attrs.compilation.inline_never
fn caller_returns_pair() -> Pair {
    let r: i32 = do {
        let a = effectful_helper();
        a + 35i32
    }# {
        ping() => resume(1i32),
    };
    Pair { a: r.as(u64), b: 10u64 }
}

fn main() -> i32 {
    let p = caller_returns_pair();
    return (p.a + p.b).as(i32);
}
```

### Repro C — `inline effect` Request Inside `PatView::Then` Leaves Unrewritten Request After Handler Deletion -> `SIGSEGV` (`w84_7g_inline_effects_request_in_then_sigsegv.fl`)
```flurry
inline effect ping() -> i32;

^attrs.compilation.inline_never
fn call_inline_effect_in_then() -> i32 {
    let r: i32 = do {
        if false {
            let _ = ping();
        }
        let out: i32 = 1i32 match {
            _ and do { let x = ping(); x > 0i32 } is _ => 42i32,
        };
        out
    }# {
        ping() => resume(7i32),
    };
    return r;
}

fn main() -> i32 {
    return call_inline_effect_in_then();
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Repro A (`w84_7c`)**:
  - **Expected**: `O0=142 | O2=142` (`a = 7`, `a + 35 = 42`, `_t.drop()` adds `100`).
  - **Actual**: `check_rc=0`, **`O0=7 | O2=7`** — `return 7i32;` returns directly out of `caller_with_drop`, skipping `a + 35i32` AND leaking `_t` (`Track.drop` never runs)!
- **Repro B (`w84_7e`)**:
  - **Expected**: `O0=52 | O2=52`.
  - **Actual**: `check_rc=0`, **build fails at both `-O0` and `-O2`** with:
    `LLVM module verification failed (pre-opt): Function return type does not match operand type of return inst! ret i32 7 { i64, i64 }`
- **Repro C (`w84_7g`)**:
  - **Expected**: `O0=42 | O2=42`.
  - **Actual**: `check_rc=0`, **`O0=139 (SIGSEGV) | O2=232`** — `EffectHandle` was deleted while `ping()` inside `PatView::Then` remained unrewritten!

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w84_wave24/verify_w84_soundness.py::verify_0277_inline_effects_pattern_exprs`:
- Counterexample: `[return_in_body = False, return_in_pat_expr = True, walker_visits_pat_expr = False]` (SAT).
- Fix soundness: `walker_visits_pat_expr == True` proves caller-return hijacking UNSAT.

## Root Cause Analysis
`visit_inst_children` (`inline_effects.rs:3394`), `inst_tree_contains_return` (`3237`), `inst_tree_contains_resume` (`3259`), `is_handler_closed`, `eliminate_handler_requests`, and `collect_bound_locals_and_loops` (`3355`) only visit instruction operands (`IirId` children) and NEVER traverse embedded `IirId` expressions stored inside `PatternStore` (`PatView::Then { value, .. }` and `PatView::Guard { condition, .. }`) attached to `Match`, `ErrorElim`, `LetPattern`, and `EffectHandle` arms.
1. When an inlined callee's only `Return` resides inside `PatView::Then` / `PatView::Guard`, `inst_tree_contains_return` returns `false`, leaving `ret_label = None` so `UnitCloner` splices a raw `IirInstView::Return` directly into the caller.
2. When an `EffectRequest` resides inside `PatView::Then` / `PatView::Guard`, `is_handler_closed` and `eliminate_handler_requests` never see or rewrite it, so `optimize_inline_effects` deletes the enclosing `EffectHandle` leaving an unhandled effect request at runtime.

## Recommended Fix
Add a `visit_pattern_insts(store: &PatternStore, pat: PatId, f: &mut impl FnMut(IirId))` helper (recursing into `PatView::Then { value }` and `PatView::Guard { condition }` as well as compound subpatterns) and integrate it into `inst_tree_contains_return`, `inst_tree_contains_resume`, `is_handler_closed`, `eliminate_handler_requests` (rewriting patterns in `Match`/`ErrorElim`/`LetPattern`/`EffectHandle`), and `collect_bound_locals_and_loops`.
