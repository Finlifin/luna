# Issue 0112: Closures Assigning to Outer `var` Locals Never Capture the Variable — Lost Mutations (`O0/O2=10`) and Uninitialized-Stack `Drop` UB (`Box.drop` on Uninit Alloca, `O0=0 | O2=10`)

- **Severity**: Sev-0 (Catastrophic memory safety UB — calling `Drop` on uninitialized stack memory inside closures + O0-vs-O2 divergence + silent loss of all outer-`var` mutations across `=`, `+=`, `n = n + 1`, and `p.a = ...`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open on `dev@84a05d05` and verified open on `luna-s1-w34` (`sound/fixes@24530a89`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:19582-19623` (`resolve_assign_place_inner` resolves `OwnedExprKind::ResolvedLocal` directly to outer `LocalIdx` without capturing it into `elab.captures`)
  - `compiler/fcu_elab/src/exprs.rs:20286-20312` (`commit_assign_place` emits `Assign(outer_local, rhs)` inside closure body without pointer capture or `mark_local_address_taken`)
  - `compiler/fcu_iir/src/lower.rs` (closure lowering emits an uninitialized local `%cl_loc_0 = alloca ...` for the uncaptured `outer_local` and invokes `Drop` on it before storing the RHS)

## Authoritative Specification

- `docs/resource-management/bindings.md` & `docs/type/runtime-dependent-type.md`:
  - A closure that mutates an enclosing `var` binding (whether write-only `n = 42`, read-modify-write `n = n + 32`, compound assignment `n += 32`, field mutation `p.a = 42`, or non-`Copy` replacement `b = Box.new(42)`) MUST capture a pointer to the outer `var` storage (or reject the capture if forbidden), never silently allocate an uninitialized shadow local inside the closure frame.

## Minimal Self-Contained Repros

### Repro A — `Box.drop` called on UNINITIALIZED stack memory + O0-vs-O2 divergence (`cmut3_write_only_box_uninit_drop.fl`)

```flurry
use std.mem.Box;

pub fn main() -> i32 {
    var b = Box<i32>.new(10);
    let replace = || { b = Box<i32>.new(42); };
    replace();
    b.get()
}
```

### Repro B — Silent loss of ALL outer `var` mutations in closures (`cmut1`, `cmut2`, `cmut4`, `cmut5`)

```flurry
-- All four return 10 instead of 42 at both O0 and O2!
-- cmut1: var n = 10; let set = || { n = 42; }; set(); n
-- cmut2: var n = 10; let inc = || { n = n + 32; }; inc(); n
-- cmut4: var n = 10; let inc = || { n += 32; }; inc(); n
-- cmut5: var p = Pair { a: 10, b: 20 }; let f = || { p.a = 42; }; f(); p.a
```

## Expected vs Actual Output

- **Expected**: Every program (`cmut1`–`cmut5`) MUST mutate the outer `var` and exit with **`42`** at both `-O0` and `-O2`, properly dropping the old `Box(10)` and keeping `Box(42)` alive in `b`.
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` = `luna-s1-w34`, `--sysroot tmp/formals/deep-audit/library-s1-w34`):
  - `cmut3_write_only_box_uninit_drop.fl`: **`O0=0` vs `O2=10`** (O0-vs-O2 divergence + `Box.drop` invoked on uninitialized stack memory `%cl_loc_0` + `Box(42)` leaked!)
  - `cmut1_write_only_i32.fl`: **`O0=10 | O2=10`** (expected `42`)
  - `cmut2_rmw_i32.fl`: **`O0=10 | O2=10`** (expected `42`)
  - `cmut4_compound_assign_i32.fl`: **`O0=10 | O2=10`** (expected `42`)
  - `cmut5_field_assign_struct.fl`: **`O0=10 | O2=10`** (expected `42`)
  - Emitted pre-opt LLVM IR for `cmut3`'s `closure0`:
    ```llvm
    define fastcc void @...closure0() #0 {
    entry:
      %cl_loc_1 = alloca ptr, align 8
      %cl_loc_0 = alloca { i64, { i64, i64 } }, align 8   ; UNINITIALIZED!
      %call = call fastcc { i64, { i64, i64 } } @Box.new(i32 42)
      call fastcc void @Box.drop(ptr %cl_loc_0)           ; UB: drops uninit stack garbage!
      store { i64, { i64, i64 } } %call, ptr %cl_loc_0, align 8
      ret void                                            ; leaks Box(42), outer `b` untouched!
    }
    ```
  - Formal Z3 proof in `tmp/formals/deep-audit/round-84a05d05/verify_w17_soundness.py` (T3 PASS).

## Root Cause Analysis

1. In `compiler/fcu_elab/src/exprs.rs:19604-19616`, `resolve_assign_place_inner` resolves an assignment target `OwnedExprKind::ResolvedLocal` by calling `elab.locals.lookup_hir(*hid)` directly and returning `AssignPlace::LocalPlace { root: outer_local }` **without checking whether `outer_local` crosses an active closure capture boundary (`elab.captures`)**!
2. Even in read-modify-write `n = n + 32`, the RHS read captures `n` by value (not by pointer!), and the LHS writes to raw `outer_local`, so `frame.captured_locals` never records a pointer capture `*T` for `outer_local` (and `mark_local_address_taken(outer_local)` is never called — also contributing directly to Issue `0108`!).
3. When `fcu_iir` lowers `closure0`, `outer_local` is absent from the closure's capture list, so `fcu_iir` allocates an uninitialized stack slot `%cl_loc_0` inside `closure0` — dropping uninitialized stack memory on `Box` replacement and discarding every assignment.

## Recommended Fix

In `resolve_assign_place_inner` (`compiler/fcu_elab/src/exprs.rs:19604`) and compound-assignment / closure capture elaboration:
- When `local` belongs to an enclosing scope outside an active closure frame in `elab.captures`:
  - Capture `local` **by pointer (`*T`)** into the closure frame (allocating a pointer capture binding `cap_local: *T`, calling `elab.mark_local_address_taken(local)`, and upgrading any earlier by-value capture of `local` in the same closure frame — e.g. `n = n + 32` — to dereference the captured `*T`!).
  - Return `AssignPlace::PtrPlace` (dereferencing `cap_local` and projecting any fields through it) so writes and reads inside the closure both operate on the real outer `var` storage!
  - Note: fixing this capture-by-pointer path also ensures `fcu_verify` tracks the closure's pointer dependency on `outer_local` (preventing dangling closure escapes per Issue `0101`) AND automatically registers `outer_local` in `address_taken_locals` (closing Issue `0108`)!
