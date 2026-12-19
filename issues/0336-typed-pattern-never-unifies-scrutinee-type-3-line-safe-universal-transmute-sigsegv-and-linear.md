# Issue 0336: Typed Pattern `(p: T)` (`OwnedPatternKind::Typed`) Never Unifies `T` with Scrutinee Type — 3-Line 100% Safe Universal `transmute<A, B>` (`SIGSEGV` and `Linear` Forgery)

- **Severity**: Sev-0 (Catastrophic 3-line 100%-safe universal `transmute<A, B>` — reinterprets ANY `u64` / `i32` / struct into `*i32`, `str`, `dyn Trait`, or `Linear` resource with zero `unsafe`, zero casts, and zero diagnostics!)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: Open on `dev@c0029b89` (`luna-s1-perf2`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/patterns.rs:2581-2596` (`OwnedPatternKind::Typed(inner_id, ty_expr)` evaluates `target_ty` and passes it straight to `elaborate_pattern(..., inner_id, target_ty, mutable)` WITHOUT unifying `target_ty` against `scrutinee_ty`!)

## Authoritative Specification

- `docs/control-flow/pattern-matching/index.md` & `docs/type/index.md`:
  - A type annotation on a pattern (`(pat: T)`) MUST unify `T` against the scrutinee's static type (`E2202` on mismatch), never silently reinterpret the scrutinee's raw bits as an unrelated type `T`.
- `docs/program-verification/safety.md` & `docs/resource-management/once-clone-copy.md`:
  - Safe code MUST NOT transmute integers into pointers (`*T`), forge `str`, or fabricate `Linear` values.

## Minimal Self-Contained Repros

### Repro A — 3-Line 100%-Safe `u64 -> *i32` Transmute `SIGSEGV` (`w99_9a_typed_pattern_transmutes_u64_to_ptr_sigsegv.fl`)

```flurry
pub fn main() -> i32 {
    0xDEAD_BEEFu64 match {
        (p: *i32) => p.*,
    }
}
```

### Repro B — 100%-Safe `i32 -> Linear Ticket` Forgery (`w99_9b_typed_pattern_forges_linear_ticket.fl`)

```flurry
struct Ticket {
    code: i32,
}
impl Linear for Ticket {}

fn consume(t: Ticket) -> i32 {
    let Ticket { code } = t;
    code
}

pub fn main() -> i32 {
    42 match {
        (t: Ticket) => consume(t),
    }
}
```

### Repro C — 100%-Safe `let` Destructuring `u64 -> *i32` `SIGSEGV` (`w99_9c_typed_pattern_tuple_let_forges_ptr_sigsegv.fl`)

```flurry
pub fn main() -> i32 {
    let ((p: *i32), _) = (0xDEAD_BEEFu64, 0);
    p.*
}
```

### Repro D — 100%-Safe `FakeStr -> str` Forgery `SIGSEGV` (`w99_9d_typed_pattern_forges_str_sigsegv.fl`)

```flurry
struct FakeStr {
    addr: u64,
    len: u64,
}

pub fn main() -> i32 {
    FakeStr { addr: 0xDEAD_BEEFu64, len: 100u64 } match {
        (s: str) => s.byte(0u64) match { b? => b.as(i32), null => 0 },
    }
}
```

## Expected vs Actual Output

- **Expected**: All four programs MUST be rejected at `luna check` with `[E2202] type mismatch`.
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` -> `luna-s1-perf2`, `--sysroot library`):
  - `w99_9a_typed_pattern_transmutes_u64_to_ptr_sigsegv.fl`: **`CHECK=0 | B0=0 O0=139 (SIGSEGV) | B2=0 O2=139 (SIGSEGV)`**
  - `w99_9b_typed_pattern_forges_linear_ticket.fl`: **`CHECK=0 | B0=0 O0=42 | B2=0 O2=42`** (forges `Linear` `Ticket { code: 42 }`!)
  - `w99_9c_typed_pattern_tuple_let_forges_ptr_sigsegv.fl`: **`CHECK=0 | B0=0 O0=139 (SIGSEGV) | B2=0 O2=139 (SIGSEGV)`**
  - `w99_9d_typed_pattern_forges_str_sigsegv.fl`: **`CHECK=0 | B0=0 O0=139 (SIGSEGV) | B2=0 O2=139 (SIGSEGV)`**

## Root Cause Analysis

In `compiler/fcu_elab/src/patterns.rs:2581-2596`:

```rust
OwnedPatternKind::Typed(inner_id, ty_expr) => {
    ...
    let target_ty = crate::sigs::eval_type_expr(exec, elab.pt, file, *ty_expr, &scope)
        .map(TypeRef::from_closed)
        .unwrap_or(scrutinee_ty);
    let mut el = elaborate_pattern(exec, elab, file, *inner_id, target_ty, mutable)?;
    if target_ty.core != scrutinee_ty.core {
        el.structural_exact = false;
    }
    Ok(el)
}
```

Instead of calling `crate::exprs::unify_expected(elab, scrutinee_ty, target_ty, pat.span)?`, `OwnedPatternKind::Typed` merely sets `el.structural_exact = false` when `target_ty.core != scrutinee_ty.core` and silently retypes the binding as `target_ty`! Downstream `llvm_emit` stores the raw scrutinee value (`u64` / `i32` / `FakeStr`) directly into the `target_ty`-typed alloca (`*i32` / `Ticket` / `str`), giving every safe Flurry program a 3-line zero-cost `transmute`.

## Formal Z3 Verification

Proven in `tmp/formals/deep-audit/round-84a05d05/w99_wave39/verify_w99_soundness.py` (`T1a`/`T1b`):
- `T1a` (`SAT`): `scrut_ty = U64 != annot_ty = PtrI32` accepted without unification.
- `T1b` (`UNSAT`): unifying `scrut_ty == annot_ty` blocks arbitrary transmutation.

## Recommended Fix

In `compiler/fcu_elab/src/patterns.rs:2581-2596`:
- When `scrutinee_ty.core != TermId::ANY_TYPE` and `target_ty.core != TermId::ANY_TYPE`, call `crate::exprs::unify_expected(elab, scrutinee_ty, target_ty, pat.span)?;` (preserving `scrutinee_ty.env` for runtime-dependent types, and never silently replacing an incompatible `scrutinee_ty` with `target_ty`).
