# Issue 0261: Occurrence-Typing Narrowings Are Not Invalidated by Implicit `Drop` Destructors

- **Severity**: Sev-0 (Missing type error `E2202` after occurrence narrowing becomes stale, resulting in invalid null-pointer dereference at `-O0` and `-O0`/`-O2` divergence)
- **Status**: Resolved (`swarm/fix-elab`: `invalidate_mutable_aliases_and_effects()` invoked on block scope exit with non-`Copy` locals, non-`Copy` place overwrite in `OwnedExprKind::Assign`, non-`Copy` temporary discard in `OwnedExprKind::Semi`, wildcard/`else` pattern discard in `OwnedExprKind::Let`, and loop pre-scan in `scan_hir_expr_mutations`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/unit_elab.rs:569-619` (`invalidate_mutable_aliases_and_effects`)
  - `compiler/fcu_elab/src/exprs.rs` (`OwnedExprKind::Block` scope exit, `OwnedExprKind::Assign` local overwrite, and `OwnedExprKind::Semi` temporary discard omit `invalidate_mutable_aliases_and_effects()` when an implicit `Drop` runs)

## Authoritative Specification
- `docs/type/qualified-types/optional-type.md` & `docs/resource-management/drop-elaboration.md`:
  - Occurrence-typing narrowing (`if opt != null` refining `opt: ?T` to `T`) is valid only while `opt` cannot have been mutated since the check.
  - Implicit `Drop.drop(*self)` invocations at block exit, local reassignment, and temporary statement discard execute arbitrary user code and may mutate any address-taken local through held pointers, so they must invalidate active narrowings on address-taken locals just like explicit calls (`invalidate_mutable_aliases_and_effects()`).

## Minimal Self-Contained Repros

### Repro A — Block Scope Exit Implicit `Drop` (`w80_5_occurrence_narrowing_drop_invalidation.fl`)
```flurry
struct ResetOnDrop {
    target: *?*u64,
}
impl Drop for ResetOnDrop {
    fn drop(*self) -> void {
        self.target.*.* = null;
    }
}

fn narrowed_opt_after_block_drop() -> u64 {
    var v: u64 = 42u64;
    var opt: ?*u64 = v.ref;
    let p: *?*u64 = opt.ref;
    if opt != null {
        do {
            let _guard = ResetOnDrop { target: p };
        };
        -- `_guard` was dropped at `}`, mutating `opt` to `null`.
        -- Occurrence narrowing on `opt` MUST be invalidated here (expect E2202)!
        let inner: *u64 = opt;
        return inner.*;
    }
    return 0u64;
}

fn main() -> i32 {
    return narrowed_opt_after_block_drop().as(i32);
}
```

### Repro B — Local Overwrite `Drop` and Expression-Statement Temporary `Drop` (`w80_5b_narrowing_drop_overwrite_and_temp.fl`)
```flurry
struct ResetOnDrop {
    target: *?*u64,
}
impl Drop for ResetOnDrop {
    fn drop(*self) -> void {
        self.target.*.* = null;
    }
}

fn check_overwrite_drop() -> u64 {
    var v: u64 = 11u64;
    var opt: ?*u64 = v.ref;
    var dummy: ?*u64 = null;
    let p: *?*u64 = opt.ref;
    var g = ResetOnDrop { target: p };
    if opt != null {
        g = ResetOnDrop { target: dummy.ref };
        let inner: *u64 = opt;
        return inner.*;
    }
    return 0u64;
}

fn check_semi_temp_drop() -> u64 {
    var v: u64 = 22u64;
    var opt: ?*u64 = v.ref;
    let p: *?*u64 = opt.ref;
    if opt != null {
        ResetOnDrop { target: p };
        let inner: *u64 = opt;
        return inner.*;
    }
    return 0u64;
}

fn main() -> i32 {
    let a = check_overwrite_drop();
    let b = check_semi_temp_drop();
    return (a +% b).as(i32);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra1 --sysroot tmp/formals/deep-audit/library-s1-astra1`:
- **Expected**: `luna check` must reject `let inner: *u64 = opt;` with `E2202` (`expected *u64, found ?*u64`) in all three cases (block exit drop, overwrite drop, and expression-statement temporary drop) because `opt` is address-taken and an implicit `Drop` ran after `opt != null`.
- **Actual**:
  - Repro A (`w80_5`): `luna check` exits `0`; compiled binary exits **`O0=139 | O2=0`** (dereferencing a null `*u64` at `-O0` vs optimization folding at `-O2`).
  - Repro B (`w80_5b`): `luna check` exits `0`; compiled binary exits **`O0=139 | O2=0`** for both overwrite-drop and temporary-discard triggers.

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w80_wave20/verify_w80_soundness.py::verify_0261_occurrence_narrowing_implicit_drop`:
- Counterexample: `[opt_is_present_before = True, opt_address_taken = True, implicit_drop_runs = True, drop_writes_null = True, compiler_invalidates_on_drop = False]` — narrowing stays active while runtime value is `null`.

## Root Cause Analysis
`fcu_elab` tracks address-taken locals in `elab.address_taken_locals` and calls `elab.invalidate_mutable_aliases_and_effects()` (`compiler/fcu_elab/src/unit_elab.rs:616-619`) on explicit calls, pointer writes, and effect requests. However, elaboration never invokes `invalidate_mutable_aliases_and_effects()` at implicit `Drop` points:
1. Exiting a block scope (`OwnedExprKind::Block`) containing any local whose type may require `Drop` (or generic non-`Copy` local).
2. Overwriting a local or place (`OwnedExprKind::Assign`) whose previous value may require `Drop`.
3. Discarding a non-`Copy` temporary expression (`OwnedExprKind::Semi`, wildcard `let _ = expr;`, or unmatched pattern temporary).
(This is the elaboration-time analogue of Issue `0252` in `flow_behavior.rs`.)

## Recommended Fix
Call `elab.invalidate_mutable_aliases_and_effects()` whenever elaboration reaches an implicit `Drop` site (block exit when the popped scope declared any non-`Copy` / potentially-droppable local, local/place assignment overwriting a non-`Copy` value, and statement/wildcard discard of a non-`Copy` temporary). Also ensure loop-body pre-scans (`exprs.rs:2204`) account for implicit drops inside loop bodies.
