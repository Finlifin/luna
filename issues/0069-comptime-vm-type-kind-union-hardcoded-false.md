# Issue 0069: `comptime_vm` `eval_type_kind` Hardcodes `TypeKindQuery::Union => false` (Diverging from `fcu_ptc` & Reflection Spec)

- **Severity**: Medium-High (Comptime vs PTC Semantic Divergence / Broken `Type.predicates.is_union` in Comptime VM)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (`dev@84a05d05`)
- **Affected Subsystem**:
  - `compiler/comptime_vm/src/reflection.rs` (`eval_type_kind` L1297-1308)
- **Authoritative `docs/` Citations**:
  - [`docs/type/propositional-constraints/index.md`](../docs/type/propositional-constraints/index.md) & [`docs/type/reflection-and-layout.md`](../docs/type/reflection-and-layout.md) (`Type.predicates.is_union(T)` must return `true` iff `T` is a union type, consistently across both PTC and `comptime` evaluation)
  - Commit `b961fd8a` & `0d9c08fe` (`fcu_elab/src/ptc_bridge.rs:53` maps `"is_union"` to `TypeKind::Union`, and `reflection.rs:567` already handles `NominalKind::Union` in `concrete_struct_info`)

---

## Summary

In `compiler/comptime_vm/src/reflection.rs:1297-1308`, `eval_type_kind` properly checks `NominalKind::Struct`, `NominalKind::Enum`, and `NominalKind::Newtype`, **but hardcodes `TypeKindQuery::Union => false`**:

```rust
TypeKindQuery::NominalStruct => {
    nominal_kind_of(host, staged, operand) == Some(NominalKind::Struct)
}
TypeKindQuery::NominalEnum => {
    nominal_kind_of(host, staged, operand) == Some(NominalKind::Enum)
}
TypeKindQuery::NominalNewtype => {
    nominal_kind_of(host, staged, operand) == Some(NominalKind::Newtype)
}
TypeKindQuery::Record => matches!(view, TermData::Record(_)),
TypeKindQuery::Union => false,
```

Even though `nominal_kind_of(host, staged, operand)` ALREADY returns `Some(NominalKind::Union)` for union declarations (both `DeclKind::Union` and staged synthesized unions in `StagedSynthDefs`, as used directly in `reflection.rs:567`!), `eval_type_kind` unconditionally returns `false` for `TypeKindQuery::Union`.

This causes `Type.predicates.is_union(U)` evaluated in the comptime VM (including `meta.definitions.UnionBuilder` drafts, generic comptime reflection helpers, and `const` initializers) to return **`false`**, directly contradicting `fcu_ptc`'s `Atom::HasKind(U, TypeKind::Union)` (which evaluates to **`true`**).

---

## Root Cause Analysis & Recommended Fix

In `compiler/comptime_vm/src/reflection.rs:1307`, change:

```rust
TypeKindQuery::Union => false,
```

to:

```rust
TypeKindQuery::Union => nominal_kind_of(host, staged, operand) == Some(NominalKind::Union),
```

and add a unit test in `compiler/comptime_vm/tests/fcu_memo_synth_reflection.rs` verifying `eval_type_kind(..., TypeKindQuery::Union, union_ty) == ValBool(true)` and `ValBool(false)` for structs/enums/primitives.
