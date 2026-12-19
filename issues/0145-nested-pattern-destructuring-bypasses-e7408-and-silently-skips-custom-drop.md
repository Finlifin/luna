# Issue 0145: Nested Pattern Destructuring `let (Guard { b, tag: _ }, _) = (g, 0);` Bypasses `E7408` and Silently Skips Custom `Drop.drop(*self)` (Second-Order Bypass of `0097`)

- **Severity**: **Sev-0 (Resource-Safety / RAII Soundness Bypass — Second-Order Bypass of `0097`)**
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: `Open` on `sound/fixes@90d3e8f2` (`luna-s1-w7`, `--sysroot library-s1-w7`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/affine_cleanup.rs` (`ExprView::LetPattern` / `ExprView::Match` only checks custom-`Drop` destructuring at the top-level pattern, ignoring nested `Record` / `Tuple` sub-patterns like `let (Guard { b, tag: _ }, _) = (g, 0);`!)

## Authoritative `docs/` Citations
- `docs/resource-management/drop-elaboration.md:117–136`: Moving a field out of ANY struct implementing custom `Drop` MUST run `check_partial_move_user_drop` (`E7408` if `Drop.drop(*self)` accesses the moved-out field) and MUST invoke user `Drop.drop(*self)` on valid partial moves; destructuring MUST NEVER silently skip `Drop.drop(*self)` regardless of pattern nesting depth!

## Summary
Wave 7 closed `0097` for top-level struct destructuring (`let Guard { b, tag: _ } = g;`, `g match { Guard { b, tag: _ } => ... }`, and `o.g.b`). However, nesting the struct pattern inside a tuple (or outer struct) pattern — `let (Guard { b, tag: _ }, _) = (g, 0);` — completely bypasses Wave 7's `LetPattern` check:
1. **`E7408` is NOT emitted** even though `Guard.drop(*self)` reads `self.b.as_ptr().*` (the moved-out `Box<i32>`!).
2. **`Guard.drop(*self)` NEVER RUNS (`DROPS == 0`)**! Any RAII resource guard (`MutexGuard`, `RwLockGuard`, `File`, custom cleanup guard) wrapped in `(g, 0)` and nested-destructured silently leaks its destructor forever in 100% safe Flurry!

## Minimal Self-Contained Repro (`so097c_nested_destructure_skips_drop.fl`)
```flurry
use std.prelude.*;
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct Guard { b: Box<i32>, tag: i32 }
impl Drop for Guard {
    fn drop(*self) {
        let _ = DROPS.fetch_add(1u64, AtomicOrdering.seq_cst);
        let _ = self.b.as_ptr().*;
    }
}

fn work() -> i32 {
    let g = Guard { b: Box<i32>.new(10), tag: 1 };
    let (Guard { b, tag: _ }, _) = (g, 0);
    b.as_ptr().*
}

fn main() -> i32 {
    let r = work();
    -- Expected: E7408 compile error! Actual: compiles cleanly AND DROPS == 0!
    if r == 10 and DROPS.load(AtomicOrdering.seq_cst) == 0u64 { 99 } else { 1 }
}
```

## Exact Expected vs Actual Output
Commands run against `tmp/formals/deep-audit/luna-current` (`luna-s1-w7`, `sound/fixes@90d3e8f2`) with `--sysroot tmp/formals/deep-audit/library-s1-w7`:
- **Expected**: `luna check` rejects `let (Guard { b, tag: _ }, _) = (g, 0);` with `[E7408]` (cannot destructure custom-`Drop` struct `Guard` whose `Drop.drop` reads moved-out field `b`), matching top-level `let Guard { b, tag: _ } = g;`.
- **Actual**:
  - `luna check`: **exit 0**
  - `-O0` run: **exit 99** (`r == 10` AND `DROPS == 0` — `Guard.drop(*self)` was silently skipped!)
  - `-O2` run: **exit 99**

## Formal Verification (Z3)
Modeled in `tmp/formals/deep-audit/round-84a05d05/w32/verify_w32_soundness.py`:
- `0145 Nested destructuring let (Guard { b, tag: _ }, _) skips E7408 & Drop`: **SAT**.

## Root Cause & Recommended Fix
In `compiler/fcu_verify/src/affine_cleanup.rs` (and `fcu_elab/src/patterns.rs` if applicable):
- Recursively walk sub-patterns inside `PatView::Tuple`, `PatView::Record`, `PatView::AnonRecord`, `PatView::Variant`, `PatView::OptionalPresent`, `PatView::ErrorOk`, and `PatView::ErrorErr` during `LetPattern` and `Match` checking!
- Whenever ANY nested destructuring pattern matches a type with custom `Drop` (e.g., `Guard { b, tag: _ }` nested inside `(Guard { ... }, _)` or `Some(Guard { ... })` or `Outer { g: Guard { ... } }`), run `check_partial_move_user_drop` (`E7408`) and either emit parent-level `Drop.drop(*self)` (if valid partial move) or reject nested partial destructuring of custom-`Drop` types with `E7408`/`E2236` so user `Drop.drop(*self)` can NEVER be silently skipped!
