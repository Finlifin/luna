# Issue 0337: `or`-Patterns (`p1 or p2`) Skip Binding Type Unification and Identical Binder-Set Verification — 100% Safe `u64 -> *i32` `SIGSEGV`, `Linear` Forgery, and Uninitialized-Stack Dereference

- **Severity**: Sev-0 (100% safe arbitrary type confusion across `or`-pattern alternatives — `u64 -> *i32` `SIGSEGV`, `i32 -> Linear Ticket` forgery, AND uninitialized-stack `*i32` dereference `SIGSEGV` when one alternative omits a binder!)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `f9e2bf73`. Originally: Open on `dev@c0029b89` (`luna-s1-perf2`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/patterns.rs:455-472` (`OwnedPatternKind::Binding` reuses `existing: LocalIdx` from `elab.or_pat_bindings` WITHOUT unifying `bind_ty` against `elab.current_local_ty(existing)`!)
  - `compiler/fcu_elab/src/patterns.rs:2942-2975` (`OwnedPatternKind::Or(alts)` collects all bindings into a single flat `BTreeMap` without verifying that EVERY alternative binds the exact same set of variable names with compatible types and mutability!)

## Authoritative Specification

- `docs/control-flow/pattern-matching/index.md:78`:
  > **`or`**：`p1 or p2`；两侧绑定结构须兼容。
- `docs/resource-management/moves-and-initialization.md` & `docs/program-verification/safety.md`:
  - Every alternative of an `or`-pattern MUST bind the exact same set of variable names with identical (unified) types and binding modes, so that entering the arm body guarantees every bound local is initialized with a value of its declared static type.

## Minimal Self-Contained Repros

### Repro A — `or`-pattern binding type mismatch transmutes `u64 -> *i32` -> 100% safe `SIGSEGV` (`w99_7a_or_pattern_type_mismatch_sigsegv.fl`)

```flurry
enum E {
    a(u64),
    b(*i32),
}

pub fn main() -> i32 {
    let e = E.a(0xDEAD_BEEFu64);
    e match {
        .b(x) or .a(x) => x.*,
    }
}
```

### Repro B — `or`-pattern binding type mismatch forges `Linear` `Ticket` from `i32` (`w99_7b_or_pattern_linear_mismatch.fl`)

```flurry
struct Ticket {
    code: i32,
}
impl Linear for Ticket {}

fn consume(t: Ticket) -> i32 {
    let Ticket { code } = t;
    code
}

enum E {
    a(i32),
    b(Ticket),
}

pub fn main() -> i32 {
    let e = E.a(42);
    e match {
        .b(t) or .a(t) => consume(t),
    }
}
```

### Repro C — `or`-pattern missing binder in 2nd alternative dereferences uninitialized stack `*i32` -> `SIGSEGV` (`w99_8d_or_pat_missing_binder_uninit_ptr_sigsegv.fl`)

```flurry
enum E {
    a(u64),
    b(*i32),
}

pub fn main() -> i32 {
    let e = E.a(0u64);
    e match {
        .b(x) or .a(0u64) => x.*,
        _ => 0,
    }
}
```

## Expected vs Actual Output

- **Expected**: All three programs MUST be rejected at `luna check` (type mismatch `[E2202]` for Repros A/B; inconsistent bindings across `or`-pattern alternatives for Repro C).
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` -> `luna-s1-perf2`, `--sysroot library`):
  - `w99_7a_or_pattern_type_mismatch_sigsegv.fl`: **`CHECK=0 | B0=0 O0=139 (SIGSEGV) | B2=0 O2=139 (SIGSEGV)`** — stores `u64` `0xDEAD_BEEF` into `x: *i32` and dereferences it!
  - `w99_7b_or_pattern_linear_mismatch.fl`: **`CHECK=0 | B0=0 O0=42 | B2=0 O2=42`** — stores `i32(42)` into `t: Ticket` (`Linear`) and consumes it!
  - `w99_8d_or_pat_missing_binder_uninit_ptr_sigsegv.fl`: **`CHECK=0 | B0=0 O0=139 (SIGSEGV) | B2=0 O2=232 (LLVM undef UB)`** — enters arm via `.a(0u64)` without ever initializing `x: *i32`, then dereferences uninitialized stack garbage!

## Root Cause Analysis

1. In `compiler/fcu_elab/src/patterns.rs:455-462`:
   ```rust
   let local = if let Some(existing) = elab
       .or_pat_bindings
       .as_ref()
       .and_then(|m| m.get(&sym).copied())
   {
       elab.alias_hir_local(pat.local_id, existing);
       existing
   } else { ... };
   ```
   When alternative 2 (`.a(x)`) binds a variable name already recorded by alternative 1 (`.b(x)`), it aliases `existing` directly **without calling `unify_expected(elab, bind_ty, elab.current_local_ty(existing), pat.span)?`** (and without checking matching `by_ref` / mutability flags!).
2. In `compiler/fcu_elab/src/patterns.rs:2942-2975`, `OwnedPatternKind::Or(alts)` runs all alternatives with a shared flat `BTreeMap` and never computes per-alternative bound-name sets to reject alternatives that omit a binder (like `.b(x) or .a(0u64)`), leaving `x` uninitialized on disk/stack when `.a(0u64)` matches!

## Formal Z3 Verification

Proven in `tmp/formals/deep-audit/round-84a05d05/w99_wave39/verify_w99_soundness.py` (`T2a`/`T2b`/`T2c`):
- `T2a` (`SAT`): `alt1_ty = PtrI32 != alt2_ty = U64` accepted on shared binder `x`.
- `T2b` (`SAT`): `alt1_binds_x = True, alt2_binds_x = False` leaves `x` uninitialized.
- `T2c` (`UNSAT`): requiring identical binder sets (`alt1_binds_x == alt2_binds_x`) AND unified binder types (`alt1_ty == alt2_ty`) eliminates both exploits.

## Recommended Fix

1. In `compiler/fcu_elab/src/patterns.rs:455-462`: when reusing `existing` from `elab.or_pat_bindings`, unify `bind_ty` against `elab.current_local_ty(existing)` (`crate::exprs::unify_expected`) and check identical `by_ref` / mutability mode.
2. In `compiler/fcu_elab/src/patterns.rs:2942-2975`: track the set of variable names bound by EACH alternative of `OwnedPatternKind::Or(alts)` independently and emit a hard elaboration error whenever any alternative's bound-name set differs from the first alternative's set (recursively for nested `or`-patterns).
