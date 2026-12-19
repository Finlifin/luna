# Issue 0118: Effect Handler Arm Parameter Arity Mismatch Silently Accepted by `luna check`, Binding Phantom `DomainMarker(Any)` Locals and Crashing `fcu_iir` Backend

- **Severity**: High (Elaboration false accept on arity-mismatched effect handler arms, introducing untyped `DomainMarker(Any)` phantom bindings that crash `fcu_iir` emission)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open on `dev@84a05d05` and verified open on `luna-s1-w34` (`sound/fixes@24530a89`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs` (effect handler arm elaboration fails to validate handler arm pattern parameter count against the effect operation's declared parameter arity)

## Authoritative Specification

- `docs/type/handlers.md` & `docs/algebraic-effect-and-delimited-continuation/index.md`:
  - Each handler arm `op(p1, ..., pn) => body` MUST match the exact parameter arity of the declared effect operation `op`. Passing extra or fewer parameters in a handler arm is a static elaboration error.

## Minimal Self-Contained Repros

### Repro A — Excess parameter in 0-arg effect arm crashes `fcu_iir` (`ef1_nested_same_effect_drop.fl`)

```flurry
effect ask() -> i32;

fn inner() -> #ask i32 { ask()# }

pub fn main() -> i32 {
    do {
        do {
            inner()
        }# {
            ask(k) => {
                let outer_v = ask()#;
                k.resume(outer_v + 2)
            },
        }
    }# {
        ask(k) => k.resume(30),
    }
}
```

### Repro B — Minimal 0-arg effect arm silently accepting phantom parameter (`ef1b_arm_arity_mismatch_ice.fl`)

```flurry
effect ask() -> i32;

pub fn main() -> i32 {
    do {
        ask()#
    }# {
        ask(extra) => {
            let _ = extra;
            42
        },
    }
}
```

## Expected vs Actual Output

- **Expected**: `luna check` MUST reject both Repro A and Repro B with an arity mismatch error (e.g., `effect handler arm for `ask` expects 0 parameters, found 1`).
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` = `luna-s1-w34`, `--sysroot tmp/formals/deep-audit/library-s1-w34`):
  - Repro B (`ef1b_arm_arity_mismatch_ice.fl`): `luna check` **exit 0**; compiles and exits `42` despite `ask` declaring 0 parameters and the arm binding `extra`!
  - Repro A (`ef1_nested_same_effect_drop.fl`): `luna check` **exit 0**; `luna build` crashes `fcu_iir` with:
    ```text
    luna: error: CGU `pkg6_mod0_s0` direct LLVM-C emission failed: (emit-error malformed-unit "indirect call in `ef1_nested_same_effect_drop.main` at SourceRange { start: 538, end: 546 } has non-callable callee (op=RawIirOp(0), ty=DomainMarker(Any), ret_ty=Primitive(I32))")
    ```
  - Formal Z3 check in `tmp/formals/deep-audit/round-84a05d05/verify_w19_soundness.py` (T3 PASS).

## Root Cause Analysis

During effect handler arm elaboration in `fcu_elab`, handler arm parameter bindings are zipped against the operation's parameter list without checking `arm_params.len() == op_params.len()` (falling back to `TermId::ANY_TYPE` / `DomainMarker(Any)` for any excess arm parameter instead of emitting a diagnostic). When the excess binding is used as a receiver/callee, `DomainMarker(Any)` slips through `luna check` and crashes `fcu_iir` with `malformed-unit`.

## Recommended Fix

In `compiler/fcu_elab/src/exprs.rs` (effect handler arm elaboration), check that the number of parameters bound by each handler arm equals the effect operation's declared parameter count (rejecting both too-few and too-many parameters with a clear elaboration error diagnostic).
