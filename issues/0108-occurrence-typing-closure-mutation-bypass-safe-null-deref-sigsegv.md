# Issue 0108: Second-Order Bypass of Issue 0066 — Occurrence Typing Fails to Invalidate Narrowed `var` Locals Mutated by Pre-Existing Closures (Direct Call & Match Guard), Allowing 100%-Safe Null Dereference `SIGSEGV (-11)`

- **Severity**: Sev-0 (100%-safe null pointer dereference `SIGSEGV (-11)` at both `-O0` and `-O2`; direct second-order bypass of the Wave 3+4 fix for Issue `0066`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open on `luna-s1-w34` (`sound/fixes@24530a89`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:20286-20312` (`commit_assign_place` on `AssignPlace::LocalPlace` fails to call `elab.mark_local_address_taken(root)` when mutating an outer local from inside a closure body)
  - `compiler/fcu_elab/src/exprs.rs:6270-6292` (closure capture construction only marks `outer_local` address-taken when `outer_local != cap_local && cap_ty == Pointer(_)`)
  - `compiler/fcu_elab/src/unit_elab.rs:173-176, 572-619` (`address_taken_locals` / `invalidate_mutable_aliases_and_effects`)

## Authoritative Specification

- `docs/type/occurrence-typing.md` & `docs/resource-management/pointers.md`:
  - Occurrence-typing narrowing (`if x != null { ... }` narrowing `x: ?*i32` to `*i32`) is only valid while `x` has not been mutated along any path, including mutations performed indirectly through mutable closures capturing `x` by reference.
  - Dereferencing a nullable `?*i32` without re-checking after a potentially mutating call must be rejected at elaboration time (`E2224`).

## Minimal Self-Contained Repros

### Repro A — Pre-existing mutating closure called inside `if x != null` (`0066_bypass_closure_mut.fl`)

```flurry
pub fn main() -> i32 {
    var v: i32 = 42;
    var x: ?*i32 = v.ref;
    let kill = || { x = null; };
    if x != null {
        kill();
        return x.*;
    }
    0
}
```

### Repro B — Pre-existing mutating closure called inside a `match` guard (`0066_bypass_guard_closure_mut.fl`)

```flurry
pub fn main() -> i32 {
    var v: i32 = 42;
    var x: ?*i32 = v.ref;
    let kill = || -> bool { x = null; true };
    if x != null {
        let r = 1 match {
            1 if kill() => x.*,
            _ => 0,
        };
        return r;
    }
    0
}
```

## Expected vs Actual Output

- **Expected**: `luna check` MUST reject both programs with `[E2224] Error: cannot dereference value of non-pointer type `?*i32`` because `kill()` mutates captured outer local `x` to `null`, invalidating the `if x != null` narrowing.
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` = `luna-s1-w34`, `--sysroot tmp/formals/deep-audit/library-s1-w34`):
  - `0066_bypass_closure_mut.fl`: `luna check` **exit 0**; O0 exit **`-11` (`SIGSEGV`)** | O2 exit **`-11` (`SIGSEGV`)**!
  - `0066_bypass_guard_closure_mut.fl`: `luna check` **exit 0**; O0 exit **`-11` (`SIGSEGV`)** | O2 exit **`-11` (`SIGSEGV`)**!
  - (Contrast: `0066_orig_reassign`, `0066_bypass_ptr_alias_mut`, `0066_bypass_preexisting_ptr_write`, `0066_bypass_preexisting_ptr_call`, `0066_bypass_loop_reassign`, and `0066_bypass_effect_handler_do` are all properly rejected on `luna-s1-w34`.)
  - Formal Z3 proof in `tmp/formals/deep-audit/round-84a05d05/verify_w16_soundness.py` (T4, T5 PASS).

## Root Cause Analysis

1. In `compiler/fcu_elab/src/exprs.rs:20286-20312` (`commit_assign_place`), assigning `x = null` inside the closure literal `let kill = || { x = null; };` takes the `AssignPlace::LocalPlace { root: x, ... }` path and calls `elab.mark_local_written(x)` **only at closure definition time** (before `if x != null`), WITHOUT calling `elab.mark_local_address_taken(x)` when `root` belongs to an enclosing scope outside the active closure capture frame (`elab.captures`).
2. Furthermore, at closure finalization (`exprs.rs:6270-6285`), `mark_local_address_taken(outer_local)` is only called if `outer_local != cap_local && cap_ty == Pointer(_)`, missing direct mutable `LocalPlace` assignments to outer `var` locals that `fcu_iir` subsequently lowers by pointer capture!
3. Consequently, when `kill()` is invoked inside `if x != null { kill(); return x.*; }` (or in a match guard `1 if kill() => x.*`), `elab.invalidate_mutable_aliases_and_effects()` iterates `elab.address_taken_locals`, does NOT find `x`, and leaves `x`'s stale `*i32` narrowing intact — dereferencing `null` at runtime.

## Recommended Fix

In `commit_assign_place` (`compiler/fcu_elab/src/exprs.rs:20286`, and compound assignments on `AssignPlace::LocalPlace`):
- Whenever `!elab.captures.is_empty()` and `root` was declared outside the innermost active closure frame (i.e., `root.index() < frame.base_local` or `root` is an outer local), immediately call `elab.mark_local_address_taken(root)`!
- Likewise, at closure capture emission (`exprs.rs:6270`), mark any outer mutable `var` local captured by reference or mutated inside the closure body via `elab.mark_local_address_taken(outer_local)` so every subsequent runtime call or effect invalidates narrowed occurrence facts on `outer_local`.
