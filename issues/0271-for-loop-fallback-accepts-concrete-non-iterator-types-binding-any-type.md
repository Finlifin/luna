# Issue 0271: `elaborate_for_expr` Fallback Accepts Arbitrary Concrete Non-`IntoIterator` Types Without `E2237`, Binding `TermId::ANY_TYPE` Inside a Synthetic `Loop`

- **Severity**: Sev-1 (Type-checking soundness bug: missing `E2237` trait bound check on `for` loops over concrete non-iterator types such as `u64` or arbitrary structs)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490) via `52709122`. Originally: Open on `luna-s1-astra2` (`dev@f5b1ca64`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs:26969-27010` (`elaborate_for_expr` "Fallback when iterator type is unresolved/parametric")

## Authoritative Specification
- `docs/control-flow/loops.md` / `library/builtin/protocols/iterator.fl`:
  - `for pat in iter { ... }` requires `iter`'s type to implement `IntoIterator` (or `Iterator`); concrete types that do not implement `IntoIterator` / `Iterator` (such as `u64` or an arbitrary `struct Track`) must be rejected at compile time with `E2237`.

## Minimal Self-Contained Repro (`w83_2d_for_non_iterator_track_loop.fl`)
```flurry
use std.sync.atomics.{AtomicU64, AtomicOrdering, static_atomic_u64};

static DROPS: AtomicU64 = static_atomic_u64(0u64);

struct Track {
    id: u64,
}
impl Drop for Track {
    fn drop(*self) -> void {
        let _ = DROPS.fetch_add(self.id.*, AtomicOrdering.seq_cst);
    }
}

fn non_iter_u64() -> i32 {
    var count: i32 = 0;
    -- `u64` does NOT implement `IntoIterator` or `Iterator`!
    for _ in 42u64 {
        count = count + 1;
        if count == 3 {
            break;
        }
    }
    return count;
}

fn non_iter_track() -> u64 {
    let t = Track { id: 10u64 };
    var i: i32 = 0;
    -- `Track` does NOT implement `IntoIterator` or `Iterator`!
    for _ in t {
        i = i + 1;
        if i == 3 {
            break;
        }
    }
    return DROPS.load(AtomicOrdering.seq_cst);
}

fn main() -> i32 {
    let a = non_iter_u64();
    let _ = non_iter_track();
    let d = DROPS.load(AtomicOrdering.seq_cst);
    return a + d.as(i32);
}
```

## Exact Expected vs Actual
Tested on `tmp/formals/deep-audit/luna-s1-astra2 --sysroot tmp/formals/deep-audit/library-s1-astra2` (`dev@f5b1ca64`):
- **Expected**: `luna check` must reject both `for _ in 42u64` and `for _ in t` with `E2237` (type does not implement `IntoIterator` / `Iterator`).
- **Actual**: `luna check` exits `0` with zero diagnostics; `luna build` compiles and runs the program with exit status **`O0=11 | O2=11`**! (And when a pattern binding `for item in s` is used, `item` receives `TermId::ANY_TYPE` (`_`)!)

## Formal Z3 Proof
Verified in `tmp/formals/deep-audit/round-84a05d05/w83_wave23/verify_w83_soundness.py::verify_0271_for_non_iterator_fallback`:
- Counterexample: `[is_concrete_type = True, impls_into_iter_or_iter = False, compiler_accepts_for = True]`.

## Root Cause Analysis
In `compiler/fcu_elab/src/exprs.rs:26969-26995`:
```rust
// Fallback when iterator type is unresolved/parametric.
elab.locals.push_scope();
let el_pat = elaborate_pattern(
    exec, elab, file, pat_id, TypeRef::from_closed(TermId::ANY_TYPE), false,
)?;
let it_ref = elab.body.emit_local(active_it_loc, active_it_ty, range);
let bind_e = elab.body.emit_let_pattern(el_pat.pat_id, it_ref, ...);
```
When `IntoIterator` / `Iterator` lookup fails, `elaborate_for_expr` unconditionally enters the "unresolved/parametric fallback" even when `active_it_ty` is completely concrete (`u64`, `Track`, etc.), silently accepting invalid `for` loops, emitting a synthetic loop with `TermId::ANY_TYPE` pattern bindings, and compiling them to native code.

## Recommended Fix
Before entering the unresolved/parametric fallback in `elaborate_for_expr`, check whether `active_it_ty.core` is actually unresolved/parametric (`ANY_TYPE`, `Rigid`, `Bound`, `Hole`, `AssociatedType`, `NormalForm`, `ComptimeCall`). For any concrete type that does not implement `IntoIterator` or `Iterator`, emit `E2237` (`trait bound not satisfied: <ty> does not implement IntoIterator or Iterator`) and return `Err(ElabError::Failed(diag))`.
