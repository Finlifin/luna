# Issue 0106: Deref Operator (`.*`) Accepts Non-Pointer Operands (`i32`, `usize`, `struct`, `str`), Passing `luna check` and Crashing LLVM Pre-Opt Verifier

- **Severity**: High (Typechecker false accept on ill-typed dereference expressions & assignments, leading to backend LLVM IR verifier crash)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open on `dev@84a05d05` / `luna-s1-w12` (`sound/fixes@5992ce01`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:2169-2232` (`OwnedExprKind::Deref` rvalue elaboration silently falls back `_ => ptr_ty` instead of rejecting non-pointer operands)
  - `compiler/fcu_elab/src/exprs.rs:20050-20083` (`OwnedExprKind::Deref` assignment LHS elaboration silently sets `elem_ty: None` instead of rejecting non-pointer operands)

## Authoritative Specification

- `docs/resource-management/pointers.md`:
  - Postfix dereference `.*` operates exclusively on pointer types `*T`, yielding a place/value of pointee type `T`.
  - Compare multi-dereference `.*+` in the very same file (`compiler/fcu_elab/src/exprs.rs:3582`), which properly checks `TermData::Pointer` and emits a type error (`"multi-dereference `.*+` requires a pointer operand"`).

## Minimal Self-Contained Repros

### Repro A — Rvalue deref of `i32` (`c4b_nonclosure_var_deref.fl`)

```flurry
pub fn main() -> i32 {
    var x: i32 = 42;
    x.*
}
```

### Repro B — Assignment deref of `i32` (`c4d_deref_nonptr_assign.fl`)

```flurry
pub fn main() -> i32 {
    var x: i32 = 42;
    x.* = 99;
    x
}
```

### Repro C — Deref of `usize`, `struct`, `str`, and captured `var` in closure (`c4e_deref_usize_lit.fl`, `c4f_deref_struct.fl`, `c4g_deref_str.fl`, `c4_closure_var_deref_ice.fl`)

```flurry
pub fn main() -> i32 {
    let a: usize = 0x1000usize;
    let v = a.*;
    0
}
```

## Expected vs Actual Output

- **Expected**: `luna check` MUST reject all 6 programs with a type error (e.g., `dereference `.*` requires a pointer operand, found `i32``).
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` = `luna-s1-w12`, `--sysroot tmp/formals/deep-audit/library-s1-w12`):
  - `luna check`: **exit 0** (silent false accept on ALL 6 programs: `i32`, `usize`, `struct S`, `str`, closure capture `x.*`, and `x.* = 99`)!
  - `luna build` (both `--opt-level 0` and `--opt-level 2`): **exit 1** with LLVM pre-opt verifier ICE:
    - Rvalue (`c4b`, `c4e`, `c4f`, `c4g`, `c4`): `LLVM module verification failed (pre-opt): Load operand must be a pointer. %ptr_load = load i32, i32 %load_0, align 4`
    - Lvalue (`c4d`): `LLVM module verification failed (pre-opt): Store operand must be a pointer.`
  - Formal Z3 proof in `tmp/formals/deep-audit/round-84a05d05/verify_w15_soundness.py` (T11 PASS).

## Root Cause Analysis

1. In `compiler/fcu_elab/src/exprs.rs:2190-2193` and `2212-2215`:
   ```rust
   let pointee = match elab.pool().view(ptr_ty.core) {
       TermData::Pointer(t) => TypeRef::new(t, ptr_ty.env),
       _ => ptr_ty,
   };
   ```
   When `ptr_ty.core` is NOT `TermData::Pointer(_)` (and not an unresolved meta/any/error recovery term), the fallback `_ => ptr_ty` silently accepts the non-pointer expression as its own "pointee" and emits `elab.body.emit_read_ptr(ptr_e, pointee, range)`.
2. Similarly, in `compiler/fcu_elab/src/exprs.rs:20075-20082` (assignment LHS):
   ```rust
   let pointee = match elab.pool().view(ptr_ty.core) {
       TermData::Pointer(inner) => Some(TypeRef::new(inner, ptr_ty.env)),
       _ => None,
   };
   Ok(AssignPlace::PtrPlace { ptr_e, elem_ty: pointee })
   ```
   A non-pointer LHS (`x.* = 99`) is silently turned into `AssignPlace::PtrPlace { elem_ty: None }`, emitting an ill-typed LLVM `store` whose destination operand is an `i32` instead of a `ptr`.

## Recommended Fix

In both `OwnedExprKind::Deref` rvalue elaboration (`exprs.rs:2190, 2212`) and assignment LHS elaboration (`exprs.rs:20075`):
- Unwrap transparent wrappers if applicable (`Lift` / `TypeCore` / alias resolution), and require `TermData::Pointer(t)` (allowing only `TermData::Error` / unresolved inference metas to defer).
- For any concrete non-pointer type (`i32`, `usize`, `struct`, `str`, `enum`, etc.), emit a proper elaboration type error (matching `.*+` at `exprs.rs:3582`) and return `Err(ElabError::Failed(diag))`.
