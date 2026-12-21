# Issue 0315: Lean 4 OSL Certificate Extractor (`formal_osl.rs`) Silently Drops Conditions, Scrutinees, Guards, Write Values, and Aggregate Subexpressions, Certifying Arbitrary `unsafe`/`Loop`/`Call` as Gap-Free (`is_complete() == true`)

- **Severity**: Sev-0 (Formal verification soundness breach: `extract_osl_certificate` violates its core boundary invariant by silently erasing unmodeled `unsafe` blocks, `Loop`s, `Call`s, `Closure`s, and `WritePtr`s inside subexpressions and emitting a 100% gap-free `is_complete() == true` Lean 4 OSL certificate)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `a68d3be2`. Originally: Open on `luna-s1-upstream1` (`dev@6db02240`)
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/formal_osl.rs:1050-1080` (`ExprView::WritePtr` drops `value` subexpression whenever it is not a literal)
  - `compiler/fcu_verify/src/formal_osl.rs:1106-1153` (`ExprView::If` drops `condition`; `ExprView::Match` drops `scrutinee` and every arm's `guard`; `ExprView::AssignPlace` drops `place` and emits no `Write`/`WritePermission`)
  - `compiler/fcu_verify/src/formal_osl.rs:1154-1186` (`ExprView::Predicate` drops `condition` subexpression)
  - `compiler/fcu_verify/src/formal_osl.rs:1214-1239` (`ExprView::EffectHandle` with `DirectPassing` replaces every handler provider expression with `OslCmd::RetConst(0)` without extracting it)
  - `compiler/fcu_verify/src/formal_osl.rs:1303-1381` (`ExprView::Tuple`, `Array`, `Record`, `AnonRecord`, `Variant`, `AddressOf`, `PtrField`, `PtrAnonField`, `FieldValue`, `ConstructStruct`, `ConstructEnum` all return `OslCmd::RetConst(0)` without traversing child expressions!)

## Authoritative Specification
- `docs/program-verification/lean-osl.md` §"与 luna 的交付边界" & `compiler/fcu_verify/src/formal_osl.rs:13-17`:
  > Every construct outside `formal/`'s finite scalar fragment (e.g. loops, general recursion, non-direct resumable algebraic effects, dynamic dispatch, `unsafe`) MUST be recorded explicitly as an `OslExtractionGap` rather than silently omitted or mis-lowered as `RetConst(0)`.
  > `OslCertificate::is_complete()` (`gaps.is_empty()`) MUST only return `true` when EVERY evaluated subexpression in the function was faithfully modeled in the Lean 4 OSL AST.

## Minimal Self-Contained Repro Scenarios (Direct Code-Level Counterexamples)
Consider any of the following functions passed to `extract_osl_certificate`:
```flurry
-- Case 1: Arbitrary `unsafe` block or infinite `while true {}` inside `if` condition
fn bypass_if_cond(p: *i32) -> i32 {
    if do { unsafe { p.* = 999; }; true } {
        1
    } else {
        2
    }
}

-- Case 2: Arbitrary `unsafe` / `Loop` / `Call` inside `match` scrutinee or arm guard
fn bypass_match_scrut_and_guard(p: *i32) -> i32 {
    (do { while true {} 0 }) match {
        x if do { unsafe { p.* = 1; }; true } => 0,
        _ => 1,
    }
}

-- Case 3: Arbitrary side-effecting `value` inside `WritePtr` (`p.* = unsafe { ... }`)
fn bypass_write_value(p: *i32, q: *i32) {
    p.* = do { unsafe { q.* = 42; }; 1 };
}

-- Case 4: Arbitrary `unsafe` / `Loop` / `Call` inside a tuple/struct/array/variant constructor
fn bypass_aggregate(p: *i32) -> (i32, i32) {
    (do { unsafe { p.* = 7; }; 1 }, 2)
}
```

## Exact Expected vs Actual Behavior (`formal_osl.rs`, `dev@6db02240`)
- **Expected**: For all four cases, `extract_osl_certificate` MUST extract every evaluated subexpression, recording `OslExtractionGap { construct: "UnsafeScope" | "Loop" | "Call" }` (so `cert.is_complete() == false`) and all `WritePermission`/`ReadPermission` obligations for `q` and `p`.
- **Actual**:
  - **Case 1 (`If`)**: `formal_osl.rs:1122-1137` ignores `condition` (`..`) and extracts `OslCmd::Choice { left: RetConst(1), right: RetConst(2) }` with **`gaps = []` (`is_complete() == true`)** and zero obligations for `p`!
  - **Case 2 (`Match`)**: `formal_osl.rs:1139-1152` ignores both `scrutinee` (`..`) and `arm.guard`, extracting `OslCmd::Choice { left: RetConst(0), right: RetConst(1) }` with **`gaps = []` (`is_complete() == true`)** despite containing BOTH an infinite `Loop` AND an `UnsafeScope` write!
  - **Case 3 (`WritePtr`)**: `formal_osl.rs:1050-1073` only inspects `LitU64`/`LitI64` on `value` and drops all other `value` expressions (`_ => 0`), emitting `OslCmd::Write { slot: p, value: 0 }` with **`gaps = []` (`is_complete() == true`)** and zero obligation for `q`!
  - **Case 4 (`Tuple`/`Array`/`Record`/`Variant`/`AddressOf`/`PtrField`)**: `formal_osl.rs:1314-1333` maps the entire expression directly to `OslCmd::RetConst(0)` without visiting any child expression, returning **`gaps = []` (`is_complete() == true`)**!
  - **Case 5 (`Predicate` / `EffectHandle(DirectPassing)` / `AssignPlace`)**: `Predicate` (`1154-1186`) drops `condition`; `EffectHandle(DirectPassing)` (`1224-1231`) replaces handler arms with `provide: RetConst(0)` without visiting handler arm bodies; `AssignPlace` (`1108`) visits `value` but drops `place` and emits no `Write`/`WritePermission` obligation!

## Root Cause Analysis
In `compiler/fcu_verify/src/formal_osl.rs:1050-1381`, `OslExtractor::extract_expr` treats composite expressions as pure leaf nodes or skips evaluated subexpressions (`condition`, `scrutinee`, `guard`, `value`, `place`, handler provider arms, tuple/array/record/variant elements). Because `OslCertificate::is_complete()` is defined purely as `self.gaps.is_empty()` (`formal_osl.rs:360`), dropping any subexpression silently launders arbitrary unmodeled `UnsafeScope`, `Loop`, `Call`, `Closure`, `DynCall`, and memory mutations into a "complete", Lean-4-checkable certificate whose generated Lean theorem proves properties of a completely different (no-op) command!

**Fix**:
1. Extract and sequence (`OslCmd::Bind`) EVERY evaluated subexpression in evaluation order:
   - `If`: bind `condition` before `Choice(then, else)`.
   - `Match`: bind `scrutinee`, and sequence each `arm.guard` before `arm.body`.
   - `WritePtr`: bind `value` (and `pointer` if complex) before `OslCmd::Write`.
   - `Predicate`: bind `condition` before `OslCmd::Check`.
   - `EffectHandle(DirectPassing)`: extract every handler arm's `body` and `guard` into `provide`.
   - `Tuple`/`Array`/`Record`/`AnonRecord`/`Variant`/`ConstructStruct`/`ConstructEnum`/`AddressOf`/`PtrField`/`PtrAnonField`: sequence `extract_expr` over every child expression (or record an explicit gap if unmodeled).
   - `AssignPlace`: resolve `place` to a tracked slot and emit `OslCmd::Write` + `WritePermission` (or `record_gap` if unresolved).

## Formal Verification (`verify_w93_soundness.py`)
- **SAT (bug)**: `cond_has_unsafe_or_loop = True, branches_pure = True => spec_has_gap = True, buggy_has_gap = False` (`is_complete() == true` on an `unsafe`/looping function).
- **UNSAT (fix)**: Sequencing all evaluated subexpressions in `OslExtractor::extract_expr` restores soundness of `OslCertificate::is_complete()`.
