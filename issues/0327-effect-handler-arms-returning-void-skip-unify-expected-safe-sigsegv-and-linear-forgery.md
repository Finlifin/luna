# Issue 0327: Effect Handler Arms Returning `void` Skip `unify_expected` for Non-`void` Result Types (100%-Safe Null-Pointer `SIGSEGV`, Uninitialized `Linear` Forgery, O0-vs-O2 UB, and LLVM Verifier ICE)

- **Severity**: Sev-0 (Critical Type-System & Memory-Safety Soundness Breach)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: Open on `dev@c0029b89` (`luna-s1-perf2`)
- **Affected Subsystem**: `compiler/fcu_elab/src/exprs.rs:8210-8219` (Direct effect arm typing) and `compiler/fcu_elab/src/exprs.rs:8286-8295` (Capturing effect arm typing)

## Authoritative `docs/` Citations

- `docs/algebraic-effect-and-delimited-continuation/index.md` & `docs/algebraic-effect-and-delimited-continuation/effect-abi.md`:
  - A direct effect handler arm must produce a value of the effect operation's declared return type (or diverge with `NoReturn`).
  - A capturing (`catch k: Continuation`) effect handler arm that does not resume (or returns after resuming) must produce a value of the enclosing `handle` expression's unified result type (or diverge with `NoReturn`).

## Root Cause Analysis

In `elaborate_effect_handle_expr`, **both** the Direct-effect arm type-check (`exprs.rs:8210-8219`) and the Capturing-effect arm type-check (`exprs.rs:8289-8293`) guard `unify_expected` with the inverted condition:

```rust
// Direct arm (exprs.rs:8210-8219):
if coerced_ty.core != TermId::NEVER
    && (coerced_ty.core != TermId::VOID || arm_expected.core == TermId::VOID)
{
    unify_expected(elab, coerced_ty, arm_expected, file.expr(arm.body).span)?;
}

// Capturing arm (exprs.rs:8289-8293):
if coerced_ty.core != TermId::NEVER
    && (coerced_ty.core != TermId::VOID || base_res_ty.core == TermId::VOID)
{
    unify_expected(elab, coerced_ty, base_res_ty, arm_span)?;
}
```

Whenever `coerced_ty.core == TermId::VOID` (e.g., an empty block `{}` or statement-only block) AND the expected type is **non-`void`** (`*i32`, `Linear` `Ticket`, `dyn Trait`, `i32`, etc.):
- `coerced_ty.core != TermId::VOID` is `false`, AND
- `expected.core == TermId::VOID` is `false`,
so `unify_expected` is **completely skipped**!

Consequences in 100% safe Flurry:
1. **Capturing (`catch k: Continuation`) effect**: `bail(_k) => {}` passes `luna check` AND compiles all the way to native code, leaving the handler's result slot uninitialized/zeroed:
   - Returning `*i32` -> **100%-safe `SIGSEGV (139)` at BOTH `-O0` and `-O2`** (`w96_12p`).
   - Returning `Linear` `Ticket` -> **100%-safe uninitialized `Linear` forgery + O0-vs-O2 stack-garbage UB** (`w96_12q`: `O0 = 42`, `O2 = 99`!).
2. **Direct / `inline` effect**: `get_ptr() => {}` and `get_ticket() => {}` pass `luna check` (`EXIT 0`), then crash LLVM module verification during `luna build` with `Function return type does not match operand type of return inst! ret {} zeroinitializer` (or `PHI node operands are not the same type as the result! %match_res = phi ptr [ zeroinitializer, ... ]` for `inline effect`).

## Minimal Self-Contained Repros

### Repro A: Capturing Effect `void` Arm -> 100%-Safe `SIGSEGV (139)` at `-O0` & `-O2`

(`tmp/formals/deep-audit/round-84a05d05/w96_wave36/w96_12p_capturing_catch_arm_void_sigsegv.fl`)

```flurry
effect bail(catch k: Continuation) -> i32;

fn make_ptr(p: *i32) -> #bail *i32 {
    let _ = bail()#;
    return p;
}

fn main() -> i32 {
    let x: i32 = 42;
    let forged: *i32 = make_ptr(x.ref)# {
        bail(_k) => {},
    };
    return forged.*;
}
```

### Repro B: Capturing Effect `void` Arm -> 100%-Safe Uninitialized `Linear` Forgery + O0-vs-O2 Divergence (`42` vs `99`)

(`tmp/formals/deep-audit/round-84a05d05/w96_wave36/w96_12q_capturing_catch_arm_void_linear.fl`)

```flurry
effect bail(catch k: Continuation) -> i32;

struct Ticket {
    code: i32,
}
impl Linear for Ticket {}

fn consume(t: Ticket) -> i32 {
    let Ticket { code } = t;
    return code + 42;
}

fn make_ticket() -> #bail Ticket {
    let _ = bail()#;
    return Ticket { code: 10 };
}

fn main() -> i32 {
    let forged: Ticket = make_ticket()# {
        bail(_k) => {},
    };
    return consume(forged);
}
```

### Repro C: Direct / `inline` Effect `void` Arm -> `luna check` False Accept + LLVM Verifier ICE

- `w96_12j_direct_arm_void_forges_ptr_sigsegv.fl` (`effect get_ptr() -> *i32;` with `get_ptr() => {}`): `CHECK=0`, `luna build` fails LLVM verify (`ret {} zeroinitializer` for `ptr`).
- `w96_12n_inline_effect_arm_void_sigsegv.fl` (`inline effect get_ptr() -> *i32;` with `get_ptr() => {}`): `CHECK=0`, `luna build` fails LLVM verify (`%match_res = phi ptr [ zeroinitializer, %arm_test_3 ]`).

## Exact Expected vs Actual Output

Commands run against `tmp/formals/deep-audit/luna-current` (`luna-s1-perf2`, `dev@c0029b89`) with `--sysroot library`:

- **Expected**: All four repros MUST be rejected at `luna check` with `E2202` (`type mismatch: expected *i32 / Ticket, found void`).
- **Actual**:
  - **Repro A (`w96_12p`)**: `luna check` -> `EXIT 0`; `luna build --opt-level 0/2` -> `EXIT 0`; execution: **`O0 = 139 (SIGSEGV)`**, **`O2 = 139 (SIGSEGV)`**.
  - **Repro B (`w96_12q`)**: `luna check` -> `EXIT 0`; `luna build --opt-level 0/2` -> `EXIT 0`; execution: **`O0 = 42`**, **`O2 = 99`** (forged `Linear` `Ticket` containing uninitialized stack/register garbage!).
  - **Repro C (`w96_12j`, `w96_12n`)**: `luna check` -> `EXIT 0`; `luna build` -> LLVM module verification ICE.

## Formal Z3 Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w96_wave36/verify_w96_soundness.py` (`prove_0327_effect_arm_void_skips_unify_expected`):
- Buggy guard `(arm_ty != 0 && (arm_ty != 1 || exp_ty == 1))` yields **SAT** counterexamples for `(arm_ty = void, exp_ty = *i32)` and `(arm_ty = void, exp_ty = Linear Ticket)`.
- Fixed guard (`if coerced_ty.core != TermId::NEVER { unify_expected(...)?; }`) is **UNSAT** for all non-diverging type mismatches.
