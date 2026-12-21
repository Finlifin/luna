# Issue 0059: `fcu_elab` `ptc_bridge` Unqualified Name/Suffix Spoofing Hijacks User Comptime Calls in `inline if` / PTC

- **Severity**: High (Silent Miscompilation of User-Defined Comptime Functions and Methods in `inline if` / PTC Propositions)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (`dev@84a05d05`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/ptc_bridge.rs` (`eval_ptc_value_term` L215-257, `extract_bit_width_of_arg` L264-281, `lower_hir_expr_to_ptc_formula` L713-720)
- **Authoritative `docs/` Citations**:
  - [`docs/type/propositional-constraints/index.md`](../docs/type/propositional-constraints/index.md) (PTC predicates are strictly the canonical `Type.predicates.*` and `Type.{size_of,align_of,stride_of,bit_width_of}` primitives)
  - [`AGENTS.md`](../AGENTS.md) §1 & §5 (Never match compiler builtins or special semantics by bare/tail name strings; resolve canonical declaration identity so user-defined items sharing a name follow ordinary semantics)

---

## Summary

Wave 2E's `ptc_bridge.rs` (`0d9c08fe`) identifies `Type.predicates.*` and `Type.{size_of,align_of,stride_of,bit_width_of}` by **unqualified tail name / suffix string matching** instead of verifying canonical `builtin.Type` / `Type.predicates` declaration identity:

1. **Unqualified method/path tail-name hijacking (`ptc_bridge.rs:713-720`)**:
   ```rust
   OwnedExprKind::Application(callee, args) => {
       let pred_name = match &file.expr(*callee).kind {
           OwnedExprKind::Projection(_, name) => Some(name.as_str()),
           OwnedExprKind::Path { segments, .. } => segments.last().map(|s| s.name.as_str()),
           _ => None,
       }?;
       lower_type_predicate_call_to_ptc(exec, elab, file, pred_name, args, depth + 1)
   }
   ```
   ANY method call `X.eq(A, B)`, `X.is_int(T)`, `X.is_struct(T)`, `X.compatible(A, B)`, `X.has_field(T, .f)`, etc. (or path call `my_mod.is_int(T)`) whose receiver is a user type/module and whose arguments evaluate to types is **silently hijacked** by `lower_hir_expr_to_ptc_formula` and replaced with the result of `builtin.Type.predicates.<name>(...)` — completely bypassing the user's comptime function body!

2. **Suffix-only layout query hijacking (`ptc_bridge.rs:215-223, 273-276`)**:
   ```rust
   let canon = resolve_intrinsic_canonical_name(file, *callee)?;
   let is_size = canon.ends_with("size_of");
   let is_align = canon.ends_with("align_of");
   let is_stride = canon.ends_with("stride_of");
   let is_bit_width = canon.ends_with("bit_width_of");
   ```
   ANY user comptime function whose name ends in `size_of`, `align_of`, `stride_of`, or `bit_width_of` (e.g., `pub comptime fn my_size_of(T: Type) -> i64 { 999i64 }`) is silently replaced by `compute_layout(T)` when appearing inside an `inline if` / `requires` / PTC comparison!

---

## Minimal Self-Contained Repros & Observed Output

### Repro 1: User Method `Checker.is_struct` / `Checker.is_int` / `Foo.eq` Hijacked by PTC

File: [`tmp/formals/deep-audit/round-84a05d05/confirm_w1/ptc_spoof_extra.fl`](../tmp/formals/deep-audit/round-84a05d05/confirm_w1/ptc_spoof_extra.fl)

```flurry
pub struct Checker {}
impl Checker {
    pub pure comptime fn is_struct(T: Type) -> bool {
        true
    }
    pub pure comptime fn is_int(T: Type) -> bool {
        false
    }
}

pub fn test_both() -> i32 {
    let a: i32 = inline if Checker.is_struct(i32) { 10i32 } else { 0i32 };
    let b: i32 = inline if Checker.is_int(i32) { 20i32 } else { 0i32 };
    a + b
}

pub fn main() -> i32 {
    test_both()
}
```

- **Command**:
  ```bash
  tmp/formals/deep-audit/luna-current build tmp/formals/deep-audit/round-84a05d05/confirm_w1/ptc_spoof_extra.fl -o /tmp/ptc_spoof --opt-level 0 --sysroot library
  /tmp/ptc_spoof
  ```
- **Expected**: `Checker.is_struct(i32)` returns `true` (`a = 10`), `Checker.is_int(i32)` returns `false` (`b = 0`) → exit code **`10`**.
- **Actual (`dev@84a05d05`)**: Exit code **`20`** at both `-O0` and `-O2`! Both user methods were silently hijacked as `Type.predicates.is_struct(i32)` (`false` → `a = 0`) and `Type.predicates.is_int(i32)` (`true` → `b = 20`).
- Similarly, [`tmp/formals/deep-audit/round-84a05d05/ptc_and_eff/ptc_projection_spoof.fl`](../tmp/formals/deep-audit/round-84a05d05/ptc_and_eff/ptc_projection_spoof.fl) (`Foo.eq(i32, i32)` returning `false`) exits with **`99`** instead of **`42`** at both `-O0` and `-O2`.

### Repro 2: User Function `my_size_of` Hijacked by `.ends_with("size_of")`

File: [`tmp/formals/deep-audit/round-84a05d05/ptc_and_eff/ptc_sizeof_suffix_spoof.fl`](../tmp/formals/deep-audit/round-84a05d05/ptc_and_eff/ptc_sizeof_suffix_spoof.fl)

```flurry
pub comptime fn my_size_of(T: Type) -> i64 {
    999i64
}

pub fn test_sizeof_spoof() -> i32 {
    inline if my_size_of(i32) == 4i64 {
        99i32
    } else {
        42i32
    }
}

pub fn main() -> i32 {
    test_sizeof_spoof()
}
```

- **Expected**: `my_size_of(i32)` returns `999i64 != 4i64` → exit code **`42`**.
- **Actual (`dev@84a05d05`)**: Exit code **`99`** at both `-O0` and `-O2`! `ptc_bridge.rs:217` matched `"my_size_of".ends_with("size_of")` and silently evaluated `Type.size_of(i32) == 4`.

---

## Root Cause Analysis & Recommended Fix

1. In `compiler/fcu_elab/src/ptc_bridge.rs:713-720`:
   - Before calling `lower_type_predicate_call_to_ptc`, verify that `*callee` resolves to a canonical `Type.predicates.*` member (i.e. receiver/prefix resolves to `builtin.Type.predicates` or the canonical `DeclId` / `TermData::Primitive(Primitive::Type)` predicate namespace), NOT an arbitrary `Projection(_, name)` or `Path` ending in `name`.
2. In `compiler/fcu_elab/src/ptc_bridge.rs:215-223` and `273-276`:
   - Do not match layout queries via `.ends_with("size_of")` / `.ends_with("align_of")` / `.ends_with("stride_of")` / `.ends_with("bit_width_of")`. Gate strictly on canonical `builtin.Type` / `builtin.types.layout` declaration or canonical path identity (e.g. exact builtin `DeclId` or canonical `Type.size_of` / `builtin::...` path check after confirming the callee belongs to `builtin`).
