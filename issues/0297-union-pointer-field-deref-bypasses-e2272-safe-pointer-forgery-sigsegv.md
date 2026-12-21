# Issue 0297: `elaborate_projection_inner` (`29b7cea5`) Skips `E2272` Union `unsafe` Check When `usage == ProjectionUse::Deref` — 10-Line 100%-Safe `u.ref.field.*` Arbitrary Pointer Forgery `SIGSEGV` (`O0=139`, `O2=0`)

- **Severity**: **Sev-0** (Universal 10-line bypass of `E2272` on untagged `union` field reads via `u.ref.field.*` or `ptr.field.*`, enabling 100%-safe arbitrary pointer forgery & `transmute` -> `SIGSEGV` at `-O0`, UB divergence `0` at `-O2`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `52709122`. Originally: `Open` (reproduced on `luna-s1-astra3` / `dev@d4ad5121`, `--sysroot library-s1-astra3`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:2440-2455` (`OwnedExprKind::Deref` passes `ProjectionUse::Deref` to `elaborate_projection_inner`)
  - `compiler/fcu_elab/src/exprs.rs:19594-19614` (`elaborate_projection_inner` guards `E2272` with `if is_union && usage != ProjectionUse::Deref && !IN_UNSAFE`)

---

## Authoritative Specification

- **`docs/type/` & `docs/program-verification/safety.md`**:
  - Reading any field of an untagged `union` performs unchecked bit-level reinterpretation of overlapping storage and MUST require an `unsafe` block or function (`E2272`), regardless of whether the read is written directly (`u.p`) or through a pointer dereference (`u.ref.p.*`, `up.p.*`).

---

## Minimal Self-Contained Repro (`w89_2_safe_union_ptr_deref_sigsegv.fl`)

```flurry
union Evil {
    n: u64,
    p: *i32,
}

fn main() -> i32 {
    let u = Evil { n: 0u64 };
    -- 100%-SAFE union field read! `u.ref.p.*` passes `ProjectionUse::Deref` which bypasses E2272!
    let forged: *i32 = u.ref.p.*;
    forged.*
}
```

---

## Exact Expected vs Actual Output

Commands executed against `tmp/formals/deep-audit/luna-s1-astra3 --sysroot tmp/formals/deep-audit/library-s1-astra3`:

- **Expected**: `luna check` and `luna build` MUST reject `u.ref.p.*` with `E2272` ("reading field `p` of union `Evil` requires an `unsafe` block or function").
- **Actual**:
  - `luna check`: **`CHECK_RC=0`** (ZERO diagnostics!)
  - `luna build --opt-level 0` & `--opt-level 2`: **`BUILD_RC: O0=0 O2=0`**
  - Native execution: **`RUN_O0=139` (`Segmentation fault`)**, **`RUN_O2=0`** (UB divergence!)

---

## Root Cause Analysis

1. When elaborating `u.ref.p.*` (`OwnedExprKind::Deref(OwnedExprKind::Projection(u.ref, "p"))`), `compiler/fcu_elab/src/exprs.rs:2440-2455` calls `elaborate_projection_inner(..., ProjectionUse::Deref, ...)` so that packed-struct field derefs (`p.packed_field.*`) can be lowered without taking an aligned pointer.
2. In `compiler/fcu_elab/src/exprs.rs:19594-19614` (updated in `29b7cea5`), the `E2272` check for union field access was inadvertently gated on `usage != ProjectionUse::Deref`:
   ```rust
   if is_union
       && usage != ProjectionUse::Deref
       && !elab.modal.contains(UnitModalFlags::IN_UNSAFE)
       && !elab.modal.contains(UnitModalFlags::IN_SPEC)
   {
       // emit E2272
   }
   ```
3. Because `u.ref.p.*` (and `up.p.*` for any `up: *Evil`, or `s.ref.u.p.*` for any union field in a struct) enters with `usage == ProjectionUse::Deref`, the `E2272` check is **completely skipped**!
4. `OwnedExprKind::Deref` then emits `ReadPtr` on the union field pointer with zero `unsafe` check, allowing 100%-safe bit-reinterpretation of ANY `Copy` type into ANY pointer or arbitrary type!
5. (Note: Distinct from `#0247`, which concerns `OwnedPatternKind::Struct` in `patterns.rs` rather than pointer-field projection dereference in `exprs.rs`.)

### Suggested Fix
- Remove `&& usage != ProjectionUse::Deref` from the `is_union` check at `compiler/fcu_elab/src/exprs.rs:19595` (preserving `usage != ProjectionUse::Deref` strictly for the packed-struct alignment check at line 19581, NOT for untagged union safety). Also verify that `OwnedExprKind::Deref` itself enforces `E2272` whenever dereferencing a union field projection.
- Formal Z3 proof (`tmp/formals/deep-audit/round-84a05d05/w89_wave29/verify_w89_soundness.py`): `[0297] Bug SAT` + `[0297] Fix UNSAT`.
