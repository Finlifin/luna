# Issue 0113: `ErrorResult` Wildcard Match Arms (`error _ =>` and `_! =>`) Skip `Drop` Cleanup (Resource Leak) and Completely Bypass `Linear` Obligation Checking (`E7409`)

- **Severity**: Sev-0 (`Linear` obligation safety completely bypassed on both `error _ =>` and `_! =>`, plus silent `Drop` resource leaks on both temporary and local `ErrorResult` matches at `-O0` and `-O2`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open on `dev@84a05d05` and verified open on `luna-s1-w34` (`sound/fixes@24530a89`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/affine_cleanup.rs:3260-3320` (`pattern_drops_linear_payload` completely omits `PatView::ErrorResult`, falling through to `_ => false`!)
  - `compiler/fcu_verify/src/affine_cleanup.rs:4876-4883` (`check_pattern_wild_discards_linear` only handles `label.is_none()` and completely ignores `label.is_some()` for `error _ =>`!)
  - `compiler/fcu_iir/src/match_dag_emit.rs:1078-1110` / `compiler/fcu_iir/src/lower.rs` (wildcard `ErrorResult` match arms fail to emit `Drop` glue for the discarded Ok/Error payload on both temporaries and locals)

## Authoritative Specification

- `docs/resource-management/linearity.md` & `docs/resource-management/drop-elaboration.md`:
  - A `Linear` value inside an `ErrorResult` (`!MustHandle T` or `!E MustClose`) MUST be consumed on every control-flow path; matching it with a wildcard (`error _ =>` or `_! =>`) MUST be rejected with `E7409` (identical to Optional `_? =>` and Enum `.a(_) =>`, which already emit `E7409`).
  - A `Drop` value inside an `ErrorResult` (`!DropErr T` or `!E OkBox`) matched by a wildcard pattern (`error _ =>` or `_! =>`) MUST run its `Drop.drop(*self)` destructor (identical to Optional `_? =>` and Enum `.a(_) =>`).

## Minimal Self-Contained Repros

### Repro A — 100%-Safe `Linear` Bypass via `error _ =>` (`w6_err_wildcard_linear_bypass.fl`)

```flurry
struct MustHandle { code: i32 }
impl Linear for MustHandle {}

fn fail() -> !MustHandle i32 { error MustHandle { code: 5 } }

pub fn main() -> i32 {
    fail() match {
        v! => v,
        error _ => 42,
    }
}
```

### Repro B — 100%-Safe `Linear` Bypass via `_! =>` (`w6b_err_ok_wildcard_linear_bypass.fl`)

```flurry
struct MustClose { code: i32 }
impl Linear for MustClose {}
enum MyErr { Fail }

fn ok() -> !MyErr MustClose { MustClose { code: 5 } }

pub fn main() -> i32 {
    ok() match {
        _! => 42,
        error _ => 0,
    }
}
```

### Repro C — Silent `Drop` Leak on `error _ =>` and `_! =>` (Both Temporary & Local Scrutinees: `w1`, `w1b`, `w5`)

```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};
static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct DropErr { code: i32 }
impl Drop for DropErr {
    fn drop(*self) { let _ = DROPS.fetch_add(1u64, AtomicOrdering.relaxed); }
}

fn fail() -> !DropErr i32 { error DropErr { code: 5 } }

pub fn main() -> i32 {
    let res = fail();
    let _ = res match { v! => v, error _ => 10 };
    DROPS.load(AtomicOrdering.relaxed).as(i32)  -- Expected 1, returns 0!
}
```

### Repro D — `let v! = fail() else { ... }` Desugars to Wildcard Error Arm, Also Skipping `Drop` (`c2`) and Bypassing `Linear` (`c3`)

```flurry
-- Linear error completely bypassed (`check=PASS`, O0/O2=42):
struct MustHandle { n: i32 }
impl Linear for MustHandle {}
fn fail() -> !MustHandle i32 { error MustHandle { n: 1 } }
fn run_it() -> i32 {
    let v! = fail() else { return 42; };
    v
}
pub fn main() -> i32 { run_it() }
```
(With `DropErr`, `let v! = fail() else { return 10; };` returns `10` instead of `20` — `DropErr.drop()` never runs!)

## Expected vs Actual Output

- **Expected**:
  - `w6_err_wildcard_linear_bypass.fl` & `w6b_err_ok_wildcard_linear_bypass.fl`: `luna check` MUST reject with `E7409`.
  - `w1_err_wildcard_drop.fl`, `w1b_err_local_wildcard_drop.fl`, `w5_err_ok_wildcard_drop.fl`: exit **`1`** (`Drop` ran once) at both `-O0` and `-O2`.
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` = `luna-s1-w34`, `--sysroot tmp/formals/deep-audit/library-s1-w34`):
  - `w6_err_wildcard_linear_bypass.fl`: `luna check` **exit 0**; O0 exit **`42`** | O2 exit **`42`** (`Linear` bypassed!)
  - `w6b_err_ok_wildcard_linear_bypass.fl`: `luna check` **exit 0**; O0 exit **`42`** | O2 exit **`42`** (`Linear` bypassed!)
  - `w1_err_wildcard_drop.fl` (`fail() match { v! => v, error _ => 10 }`): O0 exit **`0`** | O2 exit **`0`** (`Drop` skipped! Contrast named `error e =>`: `O0=1 | O2=1`)
  - `w1b_err_local_wildcard_drop.fl` (`let res = fail(); res match { v! => v, error _ => 10 }`): O0 exit **`0`** | O2 exit **`0`** (`Drop` skipped even on a named local!)
  - `w5_err_ok_wildcard_drop.fl` (`ok() match { _! => 10, error _ => 0 }`): O0 exit **`0`** | O2 exit **`0`** (`Drop` skipped!)
  - (Contrast: Optional `_? =>` and Enum `.a(_) =>` BOTH reject `Linear` with `E7409` and run `Drop` properly!)
  - Formal Z3 proof in `tmp/formals/deep-audit/round-84a05d05/verify_w17_soundness.py` (T4, T5 PASS).

## Root Cause Analysis

1. **Missing `PatView::ErrorResult` in `pattern_drops_linear_payload` (`affine_cleanup.rs:3260-3320`)**:
   `pattern_drops_linear_payload` checks `PatView::Wild`, `OptionalPresent`, `Tuple`, `Record`, and `Variant`, but completely omits `PatView::ErrorResult { label, inner }` (falling into `_ => false`), allowing temporary `ErrorResult` values with `Linear` error or Ok payloads to be silently discarded by `error _ =>` and `_! =>`.
2. **Incomplete `PatView::ErrorResult` in `check_pattern_wild_discards_linear` (`affine_cleanup.rs:4876-4883`)**:
   Only handles `label.is_none()` (Ok branch) and skips `label.is_some()` (Error branch, both typed `error E _` and catch-all `error _`).
3. **Missing `Drop` emission for wildcard `ErrorResult` match arms (`fcu_iir/src/lower.rs` & `match_dag_emit.rs`)**:
   When matching an `ErrorResult` scrutinee (temporary or local) with `error _ =>` or `_! =>`, the match-arm cleanup / DAG lowering drops neither the matched payload nor the unconsumed scrutinee, silently leaking the `Drop` resource (while `error e =>` binds a local that gets dropped at arm exit).

## Recommended Fix

1. In `compiler/fcu_verify/src/affine_cleanup.rs`:
   - Add `PatView::ErrorResult { label, inner }` handling to `pattern_drops_linear_payload` (checking `result` when `label.is_none()`, `err_ty` when `label == Some(err_ty)`, and `errors.iter().any(...)` when `label == Some(ANY_TYPE)` — also handle `DeferredErrorResult`).
   - Mirror the exact same `label.is_some()` handling in `check_pattern_wild_discards_linear` (`affine_cleanup.rs:4876-4883`).
2. In `compiler/fcu_iir/src/lower.rs` / `match_dag_emit.rs`:
   - Ensure wildcard `ErrorResult` match arms (`error _ =>` and `_! =>`) emit `Drop` glue for the discarded error/ok payload (for both temporary scrutinees and by-value local scrutinees where the wildcard arm consumes the scrutinee without binding a named local).
