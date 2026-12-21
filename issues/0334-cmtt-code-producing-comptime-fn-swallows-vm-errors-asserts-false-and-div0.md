# Issue 0334: CMTT Code-Producing `comptime fn` Silently Swallows All `ComptimeVm` Failures (`asserts(false)`, `1 / 0`) Whenever a Syntactic Trailing Quote Exists

- **Severity**: Sev-0 (Complete compile-time safety/contract bypass — `asserts(false)`, bounds checks, and `1 / 0` traps inside CMTT code generators are silently ignored, splicing guarded/invalid runtime code with `exit 0`!)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: Open on `dev@c0029b89` (`luna-s1-perf2`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/cmtt_elab.rs:910-994` (`eval_code_producing_comptime_call` swallows `Err(vm_err)` whenever `static_handle.is_some()` and falls back to `vm_res_handle.or(static_handle)`!)

## Authoritative Specification

- `docs/cmtt/index.md` & `docs/resource-management/contracts-and-verification.md`:
  - A `comptime fn` generator executes at compile time; any failed `asserts(...)`, division by zero, out-of-bounds panic, or `VmError` during code generation MUST abort compilation with a diagnostic and MUST NOT silently splice the unguarded trailing quote fragment!

## Minimal Self-Contained Repros

### Repro A — `asserts(false)` guard in CMTT generator completely bypassed (`w98_2e_cmtt_comptime_asserts_false_swallowed.fl`)

```flurry
comptime fn guarded_gen(ok: bool) -> < |- i32 > {
    asserts(ok);
    '(42)
}

pub fn main() -> i32 {
    ~<guarded_gen(false)>
}
```

### Repro B — `1 / 0` (`DivisionByZero`) in CMTT generator completely bypassed (`w98_2d_cmtt_comptime_div0_swallowed.fl`)

```flurry
comptime fn broken_gen() -> < |- i32 > {
    let _ = 1 / 0;
    '(42)
}

pub fn main() -> i32 {
    ~<broken_gen()>
}
```

### Repro C — Failing branch with `asserts(false)` before trailing quote (`w98_2f_cmtt_comptime_oob_and_wrong_branch.fl`)

```flurry
comptime fn pick_code(flag: bool) -> < |- i32 > {
    if flag {
        return '(10);
    }
    asserts(false);
    '(99)
}

pub fn main() -> i32 {
    ~<pick_code(false)>
}
```

## Expected vs Actual Output

- **Expected**: ALL THREE programs MUST fail at `luna check` with a comptime error (`[E2503] CMTT code generation failed: ... assertion failed / division by zero`).
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` -> `luna-s1-perf2`, `--sysroot library`):
  - `w98_2e_cmtt_comptime_asserts_false_swallowed.fl`: **`CHECK=0 | B0=0 O0=42 | B2=0 O2=42`** (`asserts(false)` completely ignored!)
  - `w98_2d_cmtt_comptime_div0_swallowed.fl`: **`CHECK=0 | B0=0 O0=42 | B2=0 O2=42`** (`1 / 0` completely ignored!)
  - `w98_2f_cmtt_comptime_oob_and_wrong_branch.fl`: **`CHECK=0 | B0=0 O0=99 | B2=0 O2=99`** (`asserts(false)` completely ignored, splices `99`!)

## Root Cause Analysis

In `compiler/fcu_elab/src/cmtt_elab.rs:910-994`:
1. Line `910` extracts `static_handle = resolve_expr_code_handle_in(&callee_builder, &callee_locals, &callee_expr_handles, ret_expr)` — which walks through `ExprView::Block { result, .. }` and immediately finds the trailing `'(42)` / `'(99)` `CodeHandleId` syntactically, ignoring every statement preceding it!
2. Line `944` executes the `comptime fn` in `ComptimeVm`, which properly fails with `Err(VmError::AssertionFailed)` / `Err(VmError::DivisionByZero)`.
3. Lines `972-993` then **suppress the error whenever `static_handle.is_some()`**:
   ```rust
   let vm_res_handle = match eval_res {
       Ok(val) => val.as_code(),
       Err(vm_err) => {
           if static_handle.is_none() {
               ...
               return Err(ElabError::Failed(id));
           }
           None
       }
   };
   let Some(res_handle) = vm_res_handle.or(static_handle) else { ... };
   ```
   Any CMTT generator that validates invariants (`asserts(...)`, bounds checks, layout/ABI checks) before a trailing quote expression (`'(unsafe { ... })`) has ALL its comptime safety checks silently skipped!

## Formal Z3 Verification

Proven in `tmp/formals/deep-audit/round-84a05d05/w98_wave38/verify_w98_soundness.py` (`T3a`/`T3b`):
- `T3a` (`SAT`): `vm_failed = True, has_static_handle = True` yields `compile_rejected = False`.
- `T3b` (`UNSAT`): unconditionally reporting `Err(vm_err)` makes silent swallowing unsatisfiable.

## Recommended Fix

In `compiler/fcu_elab/src/cmtt_elab.rs:972-993`:
- NEVER swallow `Err(vm_err)` when `static_handle.is_some()`! Every real `ComptimeVm` execution failure (`AssertionFailed`, `DivisionByZero`, `OutOfBounds`, `CompileError`, `BudgetExhausted`, `Panic`, etc.) MUST immediately emit `E2503` and return `Err(ElabError::Failed(id))`.
- Only use `static_handle` when VM execution was not attempted or returned an unreduced symbolic sentinel (never to mask a hard `VmError`).
