# Issue 0331: Index Assignment (`p[i] = v`, `b[i] = v`) and Compound Assignment (`x += v`) Skip `check_local_initialized` (`E2269`) — 100% Safe Uninitialized-Pointer `SIGSEGV` and `undefined` Laundering

- **Severity**: Sev-0 (100% safe dereference of uninitialized stack garbage via `p[0] = 42` / `b[0] = 42` -> `SIGSEGV` at `-O0` and LLVM `undef` dead-store divergence at `-O2`; plus `x += 1` silently reads uninitialized `undefined` storage and launders `x` into "definitely initialized"!)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: Open on `dev@c0029b89` (`luna-s1-perf2`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:21969-21985` (`resolve_assign_place_inner` index-assignment path calls `emit_local_place_value` / `emit_local_place_ptr` on `root` without calling `elab.check_local_initialized(root, lhs_span)?`)
  - `compiler/fcu_elab/src/exprs.rs:24132-24158` (`elaborate_assign_op_expr` reads `root` via `emit_local_place_value` without calling `elab.check_local_initialized(*root, lhs_span)?`, and then calls `commit_assign_place` at line `22110` which removes `root` from `elab.uninit_locals`!)

## Authoritative Specification

- `docs/resource-management/moves-and-initialization.md`:
  - A variable initialized with `undefined` MUST be definitely assigned before any read, pointer dereference, method invocation (`*self`), or read-modify-write operation (`+=`, `-=`, etc.) along all control-flow paths (`E2269`).
- `docs/program-verification/safety.md`:
  - Safe code MUST NOT dereference uninitialized pointers or invoke methods on uninitialized structs.

## Minimal Self-Contained Repros

### Repro A — Indexing an uninitialized `*Array<i32, 4>` writes through stack garbage -> 100% safe `SIGSEGV` (`w97_16a_uninit_index_assign_ptr_sigsegv.fl`)

```flurry
pub fn main() -> i32 {
    var p: *Array<i32, 4> = undefined;
    p[0] = 42;
    0
}
```

### Repro B — Indexing an uninitialized struct invokes `index_mut(*self, ...)` on uninitialized stack memory -> 100% safe `SIGSEGV` (`w97_16b_uninit_index_mut_struct_sigsegv.fl`)

```flurry
struct Bag {
    p: *i32,
}

impl Bag {
    fn index_mut(*self, _i: usize) -> *i32 {
        self.p.*
    }
}

pub fn main() -> i32 {
    var b: Bag = undefined;
    b[0usize] = 42;
    0
}
```

### Repro C — Indexing an uninitialized `Slice<i32>` traps with `SIGILL` / corrupts arbitrary memory (`w97_16h_uninit_slice_index_assign_sigsegv.fl`)

```flurry
use std.collections.Slice;

pub fn main() -> i32 {
    var s: Slice<i32> = undefined;
    s[0usize] = 42;
    0
}
```

### Repro D — Compound assignment `x += 1` reads uninitialized `undefined` local AND launders `x` as initialized (`w97_16f_uninit_compound_assign.fl`)

```flurry
pub fn main() -> i32 {
    var x: i32 = undefined;
    x += 1;
    x
}
```

## Expected vs Actual Output

- **Expected**: All four programs MUST be rejected at `luna check` with `[E2269] use of uninitialized variable ... (initialized with undefined and not definitely assigned before use)`.
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` -> `luna-s1-perf2`, `--sysroot library`):
  - `w97_16a_uninit_index_assign_ptr_sigsegv.fl`:
    - `luna check`: **`exit 0`**
    - `--opt-level 0`: **`exit 139` (`SIGSEGV`)**
    - `--opt-level 2`: **`exit 0`** (LLVM `undef` store elimination -> O0-vs-O2 UB divergence!)
  - `w97_16b_uninit_index_mut_struct_sigsegv.fl`:
    - `luna check`: **`exit 0`**
    - `--opt-level 0`: **`exit 139` (`SIGSEGV`)**
    - `--opt-level 2`: **`exit 0`** (O0-vs-O2 UB divergence!)
  - `w97_16h_uninit_slice_index_assign_sigsegv.fl`:
    - `luna check`: **`exit 0`**
    - `--opt-level 0`: **`exit 132` (`SIGILL`)**, `--opt-level 2`: **`exit 132` (`SIGILL`)** (reads uninitialized `s.len` / `s.addr`)
  - `w97_16f_uninit_compound_assign.fl`:
    - `luna check`: **`exit 0`**
    - `--opt-level 0`: **`exit 1`**, `--opt-level 2`: **`exit 1`** (reads uninitialized `x`, increments it, and removes `x` from `uninit_locals` so subsequent `x` passes!)

## Root Cause Analysis

`resolve_assign_place_inner` intentionally skips `check_local_initialized` on the base local so plain assignment (`x = 1`) can initialize an `undefined` variable. However, **two place consumers that READ or pass `&root` before writing** reuse `resolve_assign_place` without checking initialization:

1. **Index assignment (`compiler/fcu_elab/src/exprs.rs:21969-21985`)**:
   - When `target_ty` is `*T` (e.g. `p[0] = 42`), it calls `emit_local_place_value(exec, elab, root, &fields, target_ty, range)` to load the uninitialized pointer `p` — never calling `elab.check_local_initialized(root, lhs_span)?`.
   - When `target_ty` is a non-pointer container/struct (`b[0] = 42`, `s[0] = 42`), it calls `emit_local_place_ptr(exec, elab, root, &fields, range)` to pass `*Self` into `index_mut` — again never calling `elab.check_local_initialized(root, lhs_span)?`.
2. **Compound assignment (`compiler/fcu_elab/src/exprs.rs:24132-24158`)**:
   - `elaborate_assign_op_expr` resolves `place` via `resolve_assign_place` and reads the previous value via `emit_local_place_value(exec, elab, *root, fields, ...)` for both `AssignPlace::LocalPlace` and `AssignPlace::BitVecPlace`, **without calling `elab.check_local_initialized(*root, lhs_span)?`**.
   - It then finishes with `commit_assign_place`, whose `fields.is_empty()` branch (`exprs.rs:22110`) runs `elab.uninit_locals.remove(&root)`, permanently laundering the uninitialized variable into an "initialized" state!

## Formal Z3 Verification

Proven in `tmp/formals/deep-audit/round-84a05d05/w97_wave37/verify_w97_soundness.py` (`T4a`/`T4b`/`T4c`):
- `T4a` (`SAT`): `IndexAssignPtr`, `IndexAssignContainer`, and `CompoundAssign` all read `root` while `was_uninit == True` without `E2269`.
- `T4b` (`SAT`): `CompoundAssign` transitions `was_uninit` from `True` to `False` without ever initializing `root`.
- `T4c` (`UNSAT`): enforcing `check_local_initialized` on every root-reading place operation eliminates both uninit deref and laundering.

## Recommended Fix

1. In `compiler/fcu_elab/src/exprs.rs:21970-21985` (index assignment on `AssignPlace::LocalPlace`), call `elab.check_local_initialized(root, lhs_span)?;` before calling `emit_local_place_value` or `emit_local_place_ptr` (note: even for `Array<T, N>`, reading/indexing via `index_mut(*self, i)` takes `&self` of an uninitialized array unless partial-element initialization is explicitly tracked; at minimum `*T` pointers and all non-array structs/slices/containers MUST require `check_local_initialized`).
2. In `compiler/fcu_elab/src/exprs.rs:24132-24158` (`elaborate_assign_op_expr`), call `elab.check_local_initialized(*root, lhs_span)?;` for both `AssignPlace::LocalPlace` and `AssignPlace::BitVecPlace` before emitting `emit_local_place_value`.
