# Issue 0264: `AssignLocal` and `AssignPlace` Omit `invalidate_layout` for Structs and Arrays Containing Enums — 100%-Safe Enum Type-Confusion `SIGSEGV`

- **Severity**: Sev-0 (Missing `E7303` layout-invalidation check enabling 100%-safe enum payload type confusion and `SIGSEGV` at both `-O0` and `-O2`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `b965adfe`. Originally: Open on `luna-s1-astra2` (`dev@f5b1ca64`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:3661-3676` (`ExprView::AssignLocal` only calls `state.invalidate_layout(nid, expr)` when `state.nodes[nid].is_enum` is true)
  - `compiler/fcu_verify/src/memory_effects.rs:3727-3736` (`ExprView::AssignPlace` only calls `state.invalidate_layout(nid, expr)` when `state.nodes[nid].is_enum || type_is_enum(self.pt.fcu, val_ty)` is true)
  - *Note*: Distinct from Issue `0248` (which covers `WritePtr`); this bug occurs on direct local assignments `w = ...`, `arr = ...`, and struct-field assignments `o.mid = ...`.

## Authoritative Specification
- `docs/resource-management/memory-effects.md` & `docs/resource-management/pointers.md`:
  - Overwriting any memory location that contains an enum (directly or nested inside a struct, tuple, or array) while a payload pointer (`LayoutStable` view) into an enum variant is live must invalidate that view (`E7303`).

## Minimal Self-Contained Repro (`w81_5_assign_local_place_struct_enum_sigsegv.fl`)
```flurry
enum TagPtr {
    ptr(*u64),
    num(usize),
}

struct Wrap {
    e: TagPtr,
}

struct Outer {
    mid: Wrap,
}

fn test_assign_local_struct_enum() -> u64 {
    var x: u64 = 42u64;
    var w = Wrap { e: TagPtr.ptr(x.ref) };
    w.e.ref match {
        TagPtr.ptr(q) => {
            -- Overwrites `w` (a struct containing `TagPtr`) without invalidating `q`!
            w = Wrap { e: TagPtr.num(1usize) };
            return q.*.*;
        },
        TagPtr.num(_) => return 0u64,
    }
}

fn test_assign_local_array_enum() -> u64 {
    var x: u64 = 42u64;
    var arr = [TagPtr.ptr(x.ref), TagPtr.num(0usize)];
    arr[0] match {
        TagPtr.ptr(q) => {
            -- Overwrites `arr` (an Array containing `TagPtr`) without invalidating `q`!
            arr = [TagPtr.num(1usize), TagPtr.num(0usize)];
            return q.*.*;
        },
        TagPtr.num(_) => return 0u64,
    }
}

fn test_assign_place_struct_containing_enum() -> u64 {
    var x: u64 = 42u64;
    var o = Outer { mid: Wrap { e: TagPtr.ptr(x.ref) } };
    o.mid.e.ref match {
        TagPtr.ptr(q) => {
            -- Overwrites `o.mid` (type `Wrap`, which contains `TagPtr`) without invalidating `q`!
            o.mid = Wrap { e: TagPtr.num(1usize) };
            return q.*.*;
        },
        TagPtr.num(_) => return 0u64,
    }
}

fn main() -> i32 {
    let a = test_assign_local_struct_enum();
    let b = test_assign_local_array_enum();
    let c = test_assign_place_struct_containing_enum();
    return (a +% b +% c).as(i32);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Expected**: `luna check` rejects all three functions with `E7303` (use of `q` after enum layout invalidation).
- **Actual**: `luna check` exits `0` with zero diagnostics; compiled binary dereferences integer `1usize` as `*u64` and crashes with **`O0=139 (SIGSEGV) | O2=139 (SIGSEGV)`**.

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w81_wave21/verify_w81_soundness.py::verify_0264_assign_local_place_struct_enum_layout`:
- Counterexample: `[root_is_enum = False, rhs_is_enum = False, contains_nested_enum = True, variant_payload_ptr_live = True]`.

## Root Cause Analysis
1. In `compiler/fcu_verify/src/memory_effects.rs:3661-3676` (`ExprView::AssignLocal`):
   `let is_enum = state.nodes[nid.0 as usize].is_enum;` is `false` for `Wrap` (struct) and `Array<TagPtr, 2>` (array), so `state.invalidate_layout(nid, expr)` is never called even when `loc_ty` transitively contains an enum (or `Optional`/`ErrorResult`, cf. Issue `0251`).
2. In `compiler/fcu_verify/src/memory_effects.rs:3727-3736` (`ExprView::AssignPlace`):
   `state.nodes[nid.0 as usize].is_enum || type_is_enum(self.pt.fcu, val_ty)` is `false` when `place.root` is `Outer` and `val_ty` is `Wrap` (a struct transitively containing `TagPtr`), so `state.invalidate_layout(nid, expr)` is never called.

## Recommended Fix
Introduce a recursive helper `type_may_contain_tagged_union(fcu, ty, depth)` (returning `true` for enums, `Optional`, `ErrorResult`, unions, unresolved generics/type variables, and any struct/tuple/array/newtype transitively containing one) and call `state.invalidate_layout(nid, expr)` in `AssignLocal`, `AssignPlace`, and `WritePtr` (cf. `0248` & `0251`) whenever the overwritten target type may contain a tagged union.
