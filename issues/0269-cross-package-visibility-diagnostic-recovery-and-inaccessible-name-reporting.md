# Issue 0269: Cross-Package Package-Private Field & Item Access Emits Misleading `unresolved identifier` / `cannot find` Diagnostics and Lacks `E2271` Recovery & Explain Entry

- **Severity**: Sev-2 (Diagnostic Quality & Error Recovery — misleading `E2201` / `E4005` diagnostics obscure the true visibility error)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `52709122`. Originally: Open on `luna-s1-astra2` (`dev@f5b1ca64`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:1557-1559, 20602-20668` (`OwnedExprKind::Let` aborts without poisoning/binding the local on `init_res` failure; `check_struct_field_visibility` emits `E2271` without help text)
  - `compiler/fcu_elab/src/patterns.rs:1798-1805` (`OwnedPatternKind::Struct` aborts on `E2271` without binding error-typed locals for downstream recovery)
  - `compiler/resolve/src/resolver.rs:299-311, 893-911` & `compiler/resolve/src/error.rs:56-61, 83-118` (glob imports silently hide inaccessible package-private/private items so lookup falls through to `E4005: cannot find ... in this scope`; `E4012` omits the symbol name and visibility tier)
  - `compiler/luna/src/agent/explain.rs` (missing `E2271` entry)

## Authoritative Specification

- `docs/code-organization/visibility.md`: Flurry defines three visibility tiers — default package-private (accessible only within the declaring package), `private` (declaring module and its submodules), and `pub` (globally accessible along a reachable path).
- When code crosses a package or module visibility boundary, diagnostics should clearly identify the inaccessible field or item and its visibility tier without cascading spurious "unresolved identifier" / "not found in this scope" errors.

## Minimal Self-Contained Repros

### Repro A — `let` / Struct Pattern Access to Cross-Package Package-Private Field Triggers Cascading `[E2201] unresolved identifier`

```flurry
use std.collections.Vec;

fn f1() -> usize {
    let v = Vec<u32>.new();
    let x = v.raw_len;
    return x;
}

fn f2() -> usize {
    let v = Vec<u32>.new();
    let Vec { raw_len, ... } = v;
    return raw_len;
}

fn main() -> i32 {
    return 0;
}
```

### Repro B — Glob-Imported Cross-Package Package-Private Item Reports `[E4005] cannot find ... in this scope`

```flurry
use std.collections.vec.*;

fn main() -> i32 {
    let _ = slot_address(u32, 0usize, 0usize);
    return 0;
}
```

### Repro C — Explicit Cross-Package Package-Private Path Reports Generic `[E4012]` Without Symbol Name or Visibility Tier

```flurry
fn main() -> i32 {
    let _ = std.collections.vec.slot_address(u32, 0usize, 0usize);
    return 0;
}
```

## Exact Expected vs Actual

Verified with `tmp/formals/deep-audit/luna-s1-astra2 check --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):

- **Repro A**:
  - Actual:
    - Line 5 emits `[E2271] Error: field raw_len of struct Vec is package-private to package std`, followed immediately on line 6 by misleading **`[E2201] Error: unresolved identifier x`**.
    - Line 11 emits `[E2271]`, followed immediately on line 12 by misleading **`[E2201] Error: unresolved identifier raw_len`**.
  - Expected:
    - Emit only `[E2271]` with an actionable help note (e.g., suggesting `pub` on the field or using a public accessor), and register the failed `let` / pattern binding as an error-recovered (`ANY_TYPE`) local so subsequent references to `x` / `raw_len` do not emit spurious `E2201` diagnostics.
- **Repro B**:
  - Actual: `[E4005] Error: cannot find slot_address in this scope` (`not found in this scope`).
  - Expected: When a name is not found in accessible scope, check whether an imported glob source defines that name with non-`pub` (`Package` or `Private`) visibility and emit `[E4012]` stating that `<name>` exists in `<module>` but is package-private / private.
- **Repro C**:
  - Actual: `[E4012] Error: name entry or original declaration is not accessible from this module` (does not name `slot_address` or distinguish `package-private` vs `private`).
  - Expected: Include the declaration/entry name, its visibility tier (`package-private` to package `<pkg>` vs `private` to module `<mod>`), and concise remediation help.
- **`luna explain E2271`**:
  - Actual: No catalog entry exists in `compiler/luna/src/agent/explain.rs`.
  - Expected: Register `E2271` alongside `E2270` and cross-link `E4012`.

## Root Cause Analysis

1. **Missing local-binding error recovery in `fcu_elab`**:
   - In `compiler/fcu_elab/src/exprs.rs:1557-1559`, `OwnedExprKind::Let` propagates `init_res?` before binding `decl.pat` into `elab.locals`. Any error in the initializer (including `E2271` from `check_struct_field_visibility`) leaves the variable undeclared for the rest of the block, causing every later read to fail with `E2201: unresolved identifier`.
   - In `compiler/fcu_elab/src/patterns.rs:1798-1805`, `OwnedPatternKind::Struct` short-circuits on the first `check_struct_field_visibility(...)?` error before registering pattern bindings in `elab.locals`, producing the same cascading `E2201`.
2. **Inaccessible glob fallback in `resolve`**:
   - In `compiler/resolve/src/resolver.rs:299-311`, glob expansion only populates `glob_candidates` with accessible bindings, so looking up an inaccessible package-private item falls directly through to `ResolveError::UnresolvedIdentifier` (`E4005`).
   - In `compiler/resolve/src/resolver.rs:893-911`, `check_access` returns a static `ResolveError::Inaccessible` string without formatting the binding name or distinguishing `Visibility::Package` from `Visibility::Private`.
3. **Missing `E2271` catalog documentation**:
   - `compiler/luna/src/agent/explain.rs` defines `E2270` (`struct_or_union_literal`) but has no entry for `E2271` (field visibility) or `E2272` (unsafe union field access).

## Recommended Fix

1. **Error-recover `let` and struct-pattern bindings**: When `OwnedExprKind::Let` fails to elaborate `init_id` (outside speculative probes) or when `OwnedPatternKind::Struct` fails a visibility check on a field, still bind the declared pattern identifier(s) as poisoned/error-typed locals (`TermId::ANY_TYPE`) before returning `Err`, suppressing cascading `E2201` diagnostics.
2. **Enrich `E4012` and glob-fallback visibility diagnostics in `resolve`**:
   - Before returning `ResolveError::UnresolvedIdentifier`, check whether any active glob source contains a local declaration with matching `name` that failed accessibility; if so, return `ResolveError::Inaccessible` (`E4012`) instead of `E4005`.
   - Include the symbol name and exact visibility tier (`package-private to package <pkg>` vs `private to module <mod>`) in `ResolveError::Inaccessible`.
3. **Register `E2271` (and `E2272`) in `compiler/luna/src/agent/explain.rs`** and attach a concise help message to `E2271` in `check_struct_field_visibility`.
