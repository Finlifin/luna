# Issue 0344 · `elaborate_expr_guarded` catch-all `_ => emit_unit(expected)` lets `_`, `%{} fn()`, `< x: i32 |- i32 >`, and `< i32 -| x: i32 >` forge any type (`*i32` `SIGSEGV`, `Linear`) in 2 lines of 100%-safe code

- **Severity**: Sev-0 (2-line, 1-character `_` universal type forgery causing 100%-safe `SIGSEGV` at `-O0`, UB at `-O2`, and arbitrary `Linear` resource forgery)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `e8c9a978`. Originally: Open (reproduced on `luna-s1-astra4` / `dev@f9e2bf73`)
- **Affected Subsystem**: `compiler/fcu_elab/src/exprs.rs:4174-4178` (`elaborate_expr_guarded` catch-all arm for unhandled `OwnedExprKind` variants: `TyPlaceholder`, `TyClosure`, `TyClosureEnvironment`, `ContextualExprType`, `ContextualPatternType`, `ResolvedLoopLabel`, `PostLambdaBody`, `Invalid`)
- **Authoritative Spec**:
  - `docs/program-verification/safety.md` & `docs/resource-management/once-clone-copy.md` §Linear (L111): safe Flurry code must never fabricate uninitialized values of arbitrary types (`*T`, `Linear`, `str`, `dyn Trait`), and type-only / placeholder syntax (`_`, closure types, CMTT code types) is invalid in value expression position.

---

## Root Cause Analysis

At the end of `elaborate_expr_guarded` ([`compiler/fcu_elab/src/exprs.rs:4174-4178`](../compiler/fcu_elab/src/exprs.rs#L4174-L4178)), any `OwnedExprKind` variant not explicitly matched falls into a silent catch-all:

```rust
_ => {
    let ty = expected.unwrap_or(TypeRef::from_closed(TermId::VOID));
    let e = elab.body.emit_unit(ty, range);
    Ok((e, ty))
}
```

Eight `OwnedExprKind` variants defined in `compiler/fcu_elab/src/hir_repr.rs` are unhandled by `elaborate_expr_guarded`:
- `TyPlaceholder` (`_`)
- `TyClosure` (`%{} fn() -> i32`)
- `TyClosureEnvironment`
- `ContextualExprType` (`< x: i32 |- i32 >`)
- `ContextualPatternType` (`< i32 -| x: i32 >`)
- `ResolvedLoopLabel`, `PostLambdaBody`, `Invalid`

When any of these appears in value position with a contextual `expected` type (e.g., `let p: *i32 = _;`, `let tok: Ticket = _;`, `let p: *i32 = %{} fn() -> i32;`, `let p: *i32 = < x: i32 |- i32 >;`), `elaborate_expr_guarded` silently adopts `expected` as the expression's type and emits `ExprKind::Unit` typed as `expected` — bypassing `undefined` checks (`E2263`), `Linear` forgery checks (`E2269`), and all type checking! At LLVM codegen, the typed `Unit` leaves the pointer/struct slot zero/undef-initialized, producing a 2-line 100%-safe `SIGSEGV` and arbitrary `Linear` fabrication.

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: 2-Line 1-Character `_` Safe `SIGSEGV` (`w101_7a_placeholder_expr_ptr_sigsegv.fl`)
```flurry
fn main() -> i32 {
    let p: *i32 = _;
    p.*
}
```
- **Expected**: Compile-time error (`_` placeholder is not valid as a value expression).
- **Actual (`luna-s1-astra4`)**:
  - `luna check`: **exit 0** (zero diagnostics!)
  - `luna build --opt-level 0` & `--opt-level 2`: **both succeed (exit 0)**!
  - Native `-O0`: **exit 139 (`SIGSEGV`)**!
  - Native `-O2`: **exit 232** (UB)!

### Repro 2: 1-Character `_` Forges Arbitrary `Linear` Resource (`w101_7b_placeholder_expr_linear.fl`)
```flurry
struct Ticket {
    code: i32,
}
impl Linear for Ticket {}

fn consume(t: Ticket) -> i32 {
    let Ticket { code } = t;
    code
}

fn main() -> i32 {
    let tok: Ticket = _;
    consume(tok)
}
```
- **Expected**: Compile-time error (`_` is invalid in value position and cannot fabricate `Linear` `Ticket`).
- **Actual (`luna-s1-astra4`)**: `CHECK=0 | B0=0 B2=0 | O0_RC=0 | O2_RC=0` (`Linear` resource fabricated out of thin air!).

### Repro 3: Type-Only Expressions (`%{} fn() -> i32`, `< x: i32 |- i32 >`, `< i32 -| x: i32 >`) Safe `SIGSEGV` & `Linear` Forgery (`w101_7c`, `w101_7d`, `w101_7h`, `w101_7i`)
```flurry
fn main() -> i32 {
    let p: *i32 = %{} fn() -> i32;   // also: < x: i32 |- i32 >  or  < i32 -| x: i32 >
    p.*
}
```
- **Expected**: Compile-time error (type expression cannot be used as a runtime value of type `*i32` / `Ticket`).
- **Actual (`luna-s1-astra4`)**:
  - `let p: *i32 = %{} fn() -> i32; p.*`: **`CHECK=0 | B0=0 B2=0 | O0_RC=139 (SIGSEGV) | O2_RC=232`**!
  - `let p: *i32 = < x: i32 |- i32 >; p.*`: **`CHECK=0 | B0=0 B2=0 | O0_RC=139 (SIGSEGV) | O2_RC=232`**!
  - `let p: *i32 = < i32 -| x: i32 >; p.*`: **`CHECK=0 | B0=0 B2=0 | O0_RC=139 (SIGSEGV) | O2_RC=232`**!
  - `let tok: Ticket = %{} fn() -> i32; consume(tok)`: **`CHECK=0 | B0=0 B2=0 | O0_RC=0 | O2_RC=0`**!

---

## Z3 Formal Proof

Verified in `tmp/formals/deep-audit/round-84a05d05/w101_wave41/verify_w101_soundness.py`:
- `0344`: **SAT** witness (`is_type_only_expr=True, expected_ty=1 (*i32), emitted_is_unit_undef=True => accepted=True`); **UNSAT** when type-only / placeholder forms are rejected in value position.

---

## Recommended Fix

In `compiler/fcu_elab/src/exprs.rs:4174-4178`:
1. Replace the `_ =>` wildcard in `elaborate_expr_guarded` with an **exhaustive match** over `OwnedExprKind` so future variants cannot silently adopt `expected` as `Unit`.
2. Explicitly reject `TyPlaceholder` (`_`), `ResolvedLoopLabel`, `PostLambdaBody`, and `Invalid` in value position with a hard compile error (`E2202` / `E2001`), and for type-valued expressions (`TyClosure`, `TyClosureEnvironment`, `ContextualExprType`, `ContextualPatternType`), either evaluate them as `TermId::TYPE` values (in comptime/type contexts) or reject them when a runtime value of non-`Type` is expected.
