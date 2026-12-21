# Issue 0075: `fcu_elab` `uninit_locals` Fails to Isolate Non-Mandatory Control Flow (`and`/`or` RHS, Closures, Error-Catch Arms, Effect Handler Arms, `let-else`, `for` Loops) — 100% Safe Uninitialized `*T` Dereference `SIGSEGV`

- **Severity**: Critical (Sev-0 Memory Safety & O0/O2 UB Divergence)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (verified on `dev@84a05d05`)
- **Affected Subsystem**: `compiler/fcu_elab/src/exprs.rs` (`elab.uninit_locals` tracking around `L1486–1488`, `L1947–1950`, `L5031–5198`, `L5681–5864`, `L20551–20554`, and missing save/restore on `And`/`Or`, `Closure`, `ErrorCatch`, `EffectHandle`, `LetElse`, `For`)
- **Authoritative Spec Citations**:
  - `docs/resource-management/moves-and-initialization.md` (definite initialization before use along ALL control-flow paths)
  - `docs/resource-management/pointers.md` (dereferencing an uninitialized pointer is illegal in safe code)
  - `docs/program-verification/safety.md` (safe code must guarantee initialized reads)

---

## Summary

Definite-initialization checking for `var x: T = undefined;` (`E2269`) is currently implemented via a mutable `elab.uninit_locals: FxHashSet<LocalIdx>` inside `compiler/fcu_elab/src/exprs.rs`. Whenever an assignment `p = rhs` is elaborated (`L20553`), `elab.uninit_locals.remove(&root)` unconditionally marks `p` as definitely initialized.

`exprs.rs` saves/restores/unions `elab.uninit_locals` ONLY around `Loop` (`L1947`), `If` (`L5031`), and `Match` (`L5681`), and **completely forgets** to isolate `elab.uninit_locals` across **SEVEN** non-mandatory / deferred / zero-trip control-flow constructs:

1. **Short-circuit `and` RHS**: `false and do { p = a.ref; true }`
2. **Short-circuit `or` RHS**: `true or do { p = a.ref; true }`
3. **Uncalled closure body**: `let _f = || -> () { p = a.ref; };` (closure is NEVER called!)
4. **Error-catch arm (`expr! { ... }`)**: `always_ok()! { _ => { p = a.ref; 0i32 } }` (error branch NEVER runs!)
5. **`EffectHandle` handler arm (`do { ... }# { ... }`)**: `do { maybe_ping(false) }# { Ping() => { p = a.ref; resume(()) } }` (handler arm NEVER runs!)
6. **`let pat = expr else { ... }`**: `let _v? = opt else { p = a.ref; return 0i32; };` (`else` branch NEVER runs when `opt` is present!)
7. **Zero-trip `for` loop**: `for _i in 0i32..0i32 { p = a.ref; }` (body executes 0 times!)

In ALL SEVEN cases, assigning to `var p: *i32 = undefined;` inside the unexecuted subexpression clears `p` from `elab.uninit_locals`, allowing safe code to dereference uninitialized stack garbage `p.*` with **zero diagnostics** — crashing with **`SIGSEGV` (`rc=139`) at `--opt-level 0`** and emitting **LLVM `undef` miscompilation (`rc=232` or `0`) at `--opt-level 2`**!

---

## Minimal Self-Contained Repros

All 7 repros live in `tmp/formals/deep-audit/round-84a05d05/w5_probes/`:

### Repro 1: Short-circuit `and` RHS (`undef_shortcircuit_assign_ptr.fl`)
```flurry
pub fn main() -> i32 {
    var p: *i32 = undefined;
    var a: i32 = 42i32;
    let flag: bool = false;
    let _ = flag and do {
        p = a.ref;
        true
    };
    p.*
}
```

### Repro 2: Short-circuit `or` RHS (`undef_or_assign_ptr.fl`)
```flurry
pub fn main() -> i32 {
    var p: *i32 = undefined;
    var a: i32 = 42i32;
    let flag: bool = true;
    let _ = flag or do {
        p = a.ref;
        true
    };
    p.*
}
```

### Repro 3: Uncalled Closure Body (`undef_closure_assign_ptr.fl`)
```flurry
pub fn main() -> i32 {
    var p: *i32 = undefined;
    var a: i32 = 42i32;
    let _f = || -> () {
        p = a.ref;
    };
    p.*
}
```

### Repro 4: Unexecuted Error-Catch Arm (`undef_catch_arm_assign_ptr.fl`)
```flurry
enum MyErr { Boom }
fn always_ok() -> !MyErr i32 { 1i32 }

pub fn main() -> i32 {
    var p: *i32 = undefined;
    var a: i32 = 42i32;
    let _ = always_ok()! {
        _ => {
            p = a.ref;
            0i32
        },
    };
    p.*
}
```

### Repro 5: Unexecuted `EffectHandle` Handler Arm (`undef_effect_arm_assign_ptr2.fl`)
```flurry
effect Ping() -> ();

fn maybe_ping(b: bool) -> #Ping i32 {
    if b { Ping()#; }
    0i32
}

pub fn main() -> i32 {
    var p: *i32 = undefined;
    var a: i32 = 42i32;
    let _ = do {
        maybe_ping(false)
    }# {
        Ping() => {
            p = a.ref;
            resume(())
        },
    };
    p.*
}
```

### Repro 6: Unexecuted `let ... else` Branch (`undef_let_else_assign_ptr.fl`)
```flurry
pub fn main() -> i32 {
    var p: *i32 = undefined;
    var a: i32 = 42i32;
    let opt: ?i32 = 7i32;
    let _v? = opt else {
        p = a.ref;
        return 0i32;
    };
    p.*
}
```

### Repro 7: Zero-Trip `for` Loop (`undef_for_assign_ptr.fl`)
```flurry
pub fn main() -> i32 {
    var p: *i32 = undefined;
    var a: i32 = 42i32;
    for _i in 0i32..0i32 {
        p = a.ref;
    }
    p.*
}
```

### Formal Z3 Counterexample
Script: `tmp/formals/deep-audit/round-84a05d05/verify_w5_soundness.py`
```text
[Issue 0075: uninit_locals non-mandatory control-flow bypass] sat [elab_saves_uninit = False,
 subexpr_executes = False,
 subexpr_assigns_p = True]
```

---

## Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current` (`dev@84a05d05`) and clean sysroot `tmp/formals/deep-audit/round-84a05d05/library`:

- **Expected**: All 7 programs MUST be rejected by `luna check` with `[E2269] use of uninitialized variable 'p'`.
- **Actual**:

| Repro | `luna check` | `run --opt-level 0` | `run --opt-level 2` |
|---|---|---|---|
| `undef_shortcircuit_assign_ptr.fl` | `rc=0` | `SIGSEGV (rc=139)` | `rc=232` (LLVM UB) |
| `undef_or_assign_ptr.fl` | `rc=0` | `SIGSEGV (rc=139)` | `rc=232` (LLVM UB) |
| `undef_closure_assign_ptr.fl` | `rc=0` | `SIGSEGV (rc=139)` | `rc=232` (LLVM UB) |
| `undef_catch_arm_assign_ptr.fl` | `rc=0` | `SIGSEGV (rc=139)` | `rc=232` (LLVM UB) |
| `undef_effect_arm_assign_ptr2.fl` | `rc=0` | `SIGSEGV (rc=139)` | `rc=0` (LLVM UB) |
| `undef_let_else_assign_ptr.fl` | `rc=0` | `SIGSEGV (rc=139)` | `rc=232` (LLVM UB) |
| `undef_for_assign_ptr.fl` | `rc=0` | `SIGSEGV (rc=139)` | `rc=232` (LLVM UB) |

---

## Root Cause & Recommended Fix

1. **Immediate fix in `compiler/fcu_elab/src/exprs.rs`**:
   - Save and restore `elab.uninit_locals` around **every** non-mandatory / deferred / zero-trip subexpression:
     - `And` / `Or`: RHS must NOT clear `uninit_locals` visible after the `and`/`or` expression (restore `uninit_before_rhs` after elaborating RHS).
     - `Closure`: save/restore `uninit_locals` across closure body elaboration (and reject capturing an uninitialized outer local by value!).
     - `ErrorCatch` (`expr! { ... }`): error arms are optional (the Ok path skips all error arms), so restore `uninit_before_arms` (or union with Ok path) after elaborating catch arms.
     - `EffectHandle`: handler arms may execute 0 times (unless `direct_passing` eagerly evaluates them before the body!), so handler arms must NOT clear `uninit_locals` for the post-handle state.
     - `LetElse`: the `else` block is only executed on pattern mismatch (and diverges), so restore `uninit_before_else` after elaborating the `else` block.
     - `For` loop (and any `return while` / `break while` / `continue while` / optional coalesce / match guard): restore `uninit_before_body` after elaborating the loop body / optional subexpression.
2. **Architectural fix (aligned with `docs/program-verification/safety.md`)**:
   - Move definite-initialization verification for `undefined` into `fcu_verify/src/affine_cleanup.rs` (where `InitState` ALREADY tracks `Live`/`Moved`/`MaybeMoved` across the full `BodyIr` CFG including `Break`/`Continue`/`Return`/closures/match guards/effect handles!), using a dedicated `InitState::Uninit` state so definite assignment and affine/linear tracking share one single sound CFG dataflow engine.
