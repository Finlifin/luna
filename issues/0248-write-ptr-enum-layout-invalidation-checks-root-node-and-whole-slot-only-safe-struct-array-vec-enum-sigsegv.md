# Issue 0248 · `ExprView::WritePtr` enum layout invalidation checks only root container `n.is_enum && field == WHOLE_SLOT`, bypassing `E7303`/`E7403` for enums inside structs, `Array`, and `Vec` -> 100%-safe enum type-confusion `SIGSEGV` (`O0=139 | O2=139`)

- **Severity**: **Sev-0** (100%-safe enum variant type confusion & arbitrary pointer forgery `SIGSEGV` across structs, `Array`, `Vec`, and structs transitively containing enums — zero `unsafe`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `b965adfe`. Originally: `Open` (reproduced on `luna-s1-wave18` / `dev@ba924ba9` with `--sysroot library-s1-wave18`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/memory_effects.rs:4379-4426` (`ExprView::WritePtr` enum layout invalidation)

## Authoritative `docs/` Citations

- `docs/resource-management/memory-views.md` & `docs/resource-management/memory-effects.md`: Matching on a pointer to an enum (`*E`) yields a variant-payload view (`q: *Payload`) whose type safety depends on the enum's active discriminant remaining unchanged. Overwriting that enum — whether it lives directly in a local variable, inside a `struct` field (`h.e.ref.* = ...`), inside a nested `struct` (`ip.* = Inner { e: ... }`), inside an `Array` (`arr[1].* = ...`), or inside a `Vec` (`v[1].* = ...`) — MUST invalidate all active variant-payload views rooted in that storage (`E7303` / `E7302`).

## Root Cause Analysis

In `compiler/fcu_verify/src/memory_effects.rs:4379-4426` (`ExprView::WritePtr`):

```rust
let node_info = state
    .nodes
    .get(dep.node.0 as usize)
    .map(|n| (n.is_enum, n.origin));
if let Some((is_enum, origin)) = node_info {
    ...
    if is_enum
        && dep.strength != DepStrength::LayoutStable
        && dep.field == FootprintEntry::WHOLE_SLOT
    {
        state.invalidate_layout(dep.node, expr);
        state.bump_interior_generation(dep.node, expr);
        state.bump_rebind_generation(dep.node, expr);
        ...
    } else if write_owns_drop {
        ...
    }
}
```

This condition fails on **two** independent counts whenever a `Copy`/non-`Drop` enum (or `?T` / `!E T`) is stored inside ANY aggregate or container:
1. **`is_enum` inspects the ROOT container node `state.nodes[dep.node]`**, NOT `ptr_pointee_ty`! For `var h = Holder { e: ... }`, `var arr = [TagPtr; 2]`, `var v = Vec<TagPtr>.new()`, or `var o = Outer { inner: Inner { e: ... } }`, the root node is a `struct`, `Array`, or `Vec`, so **`is_enum` is `false`**!
2. **`dep.field == FootprintEntry::WHOLE_SLOT`** is also `false` whenever the pointer targets a struct field (`h.e.ref`) or container element (`arr[1]`, `v[1]`, `o.ref.inner`)!

Because `TagPtr` has no `Drop`, `write_owns_drop` is also `false`, so `WritePtr` falls cleanly past BOTH branches without calling `invalidate_layout`, `bump_interior_generation`, or `record_access_for_dep_with_field(..., FootprintKind::Kill, INTERIOR_SUBVIEW_FIELD, ...)`.

Consequently, ALL FOUR 100%-safe patterns compile with `check_rc=0` and overwrite `TagPtr.ptr(x.ref)` with `TagPtr.num(0x4141414141414141usize)` while `q: **u64` still points to the payload slot, dereferencing `0x4141414141414141` for an instant **`SIGSEGV` (`O0=139 | O2=139`)**!

## Minimal Self-Contained Repros

### Repro 1 — Enum Inside `struct` Field (`h.e.ref.* = ...`) (`O0=139 | O2=139`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w77_wave17/w77_8a_struct_enum_ptr_overwrite_sigsegv.fl`:

```flurry
enum TagPtr {
    num(usize),
    ptr(*u64),
}

struct Holder {
    e: TagPtr,
}

fn main() -> i32 {
    var x: u64 = 42u64;
    var h = Holder { e: TagPtr.ptr(x.ref) };
    h.e.ref match {
        TagPtr.ptr(q) => {
            h.e.ref.* = TagPtr.num(0x4141414141414141usize);
            return q.*.*.as(i32);
        },
        TagPtr.num(_) => return 0,
    }
}
```

### Repro 2 — Enum Element Inside `Array` (`arr[1].* = ...`) (`O0=139 | O2=139`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w77_wave17/w77_8b_array_enum_elem_overwrite_sigsegv.fl`:

```flurry
enum TagPtr { num(usize), ptr(*u64) }

fn main() -> i32 {
    var x: u64 = 42u64;
    var arr = [TagPtr.num(0usize), TagPtr.ptr(x.ref)];
    arr[1] match {
        TagPtr.ptr(q) => {
            arr[1].* = TagPtr.num(0x4141414141414141usize);
            return q.*.*.as(i32);
        },
        TagPtr.num(_) => return 0,
    }
}
```

### Repro 3 — Enum Element Inside `Vec` (`v[1].* = ...`) (`O0=139 | O2=139`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w77_wave17/w77_8c_vec_enum_elem_overwrite_sigsegv.fl`:

```flurry
use std.collections.Vec;
enum TagPtr { num(usize), ptr(*u64) }

fn main() -> i32 {
    var x: u64 = 42u64;
    var v = Vec<TagPtr>.new();
    v.push(TagPtr.num(0usize));
    v.push(TagPtr.ptr(x.ref));
    v[1] match {
        TagPtr.ptr(q) => {
            v[1].* = TagPtr.num(0x4141414141414141usize);
            return q.*.*.as(i32);
        },
        TagPtr.num(_) => return 0,
    }
}
```

### Repro 4 — Struct Transitively Containing an Enum (`ip.* = Inner { e: ... }`) (`O0=139 | O2=139`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w77_wave17/w77_8h_writeptr_struct_containing_enum_sigsegv.fl`:
- `ip: *Inner = o.ref.inner; ep: *TagPtr = o.ref.inner.e; ep match { TagPtr.ptr(q) => { ip.* = Inner { e: TagPtr.num(0x4141...) }; q.*.* } }` -> `check_rc=0`, **`O0=139 | O2=139`**!

## Exact Expected vs Actual Output

| Repro | Expected | Actual `check` | Actual `-O0` | Actual `-O2` |
|---|---|---:|---:|---:|
| `w77_8a_struct_enum_ptr_overwrite_sigsegv.fl` | Reject `E7303`/`E7302` | **`0` (false accept)** | **`139` (`SIGSEGV`)** | **`139` (`SIGSEGV`)** |
| `w77_8b_array_enum_elem_overwrite_sigsegv.fl` | Reject `E7303`/`E7302` | **`0` (false accept)** | **`139` (`SIGSEGV`)** | **`139` (`SIGSEGV`)** |
| `w77_8c_vec_enum_elem_overwrite_sigsegv.fl` | Reject `E7303`/`E7302` | **`0` (false accept)** | **`139` (`SIGSEGV`)** | **`139` (`SIGSEGV`)** |
| `w77_8h_writeptr_struct_containing_enum_sigsegv.fl` | Reject `E7303`/`E7302` | **`0` (false accept)** | **`139` (`SIGSEGV`)** | **`139` (`SIGSEGV`)** |

## Formal Z3 Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w77_wave17/verify_w77_soundness.py`:
- Checking `root_is_enum && whole_slot` leaves `pointee_contains_enum && !root_is_enum` uninvalidated (**SAT** counterexample).
- Invalidating whenever `type_may_contain_enum(ptr_pointee_ty)` (including enums, `?T`, `!E T`, generic type parameters, or aggregates transitively containing them) makes `pointee_contains_enum && !invalidated` **UNSAT**.

## Recommended Fix

In `compiler/fcu_verify/src/memory_effects.rs` (`ExprView::WritePtr`, around lines 4379–4456):
1. Add a recursive helper `type_may_contain_enum(fcu, ty, depth)` returning `true` for enums, `?T`, `!E T`, open type parameters / projections, and any struct/tuple/array/newtype transitively containing one (same pattern as `type_may_own_drop_resource`).
2. Trigger `state.invalidate_layout(dep.node, expr)`, `state.bump_interior_generation(dep.node, expr)`, `state.bump_rebind_generation(dep.node, expr)`, and `FootprintKind::Kill(INTERIOR_SUBVIEW_FIELD)` (and `write_ptr_param_kills` for params) whenever `(is_enum && dep.field == WHOLE_SLOT) || type_may_contain_enum(self.pt.fcu, ptr_pointee_ty, 0)` (regardless of whether `dep.node` itself is an enum or `dep.field` is a sub-field/element!).
3. Add regression tests covering all four repros (`struct` field, `Array` element, `Vec` element, and nested `struct` containing an enum).
