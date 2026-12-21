# Issue 0251 · `type_is_enum` omits `TermData::Optional` (`?T`) and `TermData::ErrorResult` (`!E T`), bypassing `E7303`/`E7403` on `opt = null` -> 100%-safe null-pointer dereference `SIGSEGV` (`O0=139 | O2=232`)

- **Severity**: **Sev-0** (100%-safe null-pointer dereference `SIGSEGV` via overwriting an active `*?T` optional with `null` in 6 lines of safe code — zero `unsafe`)
- **Status**: Resolved on branch `swarm/fix-verify` (`type_is_enum` handles `Optional`, `ErrorResult`, and `DeferredErrorResult`, and `bind_pattern_deps` propagates `LayoutStable` inside `OptionalPresent` and `ErrorResult` payload patterns).
- **Affected Subsystem**:
  - `compiler/fcu_verify/src/provider.rs:1958-1971` (`type_is_enum` only checks `DeclKind::Enum | DeclKind::SyntheticEnum`, returning `false` for `TermData::Optional` and `TermData::ErrorResult`)
  - `compiler/fcu_verify/src/memory_effects.rs:815, 836, 3661, 3727, 4401` (relies on `is_enum` / `type_is_enum` to call `state.invalidate_layout` and `bump_interior_generation`)

## Authoritative `docs/` Citations

- `docs/type/qualified-types/optional-type.md`, `docs/resource-management/memory-views.md`, & `docs/resource-management/memory-effects.md`: `?T` and `!E T` are sum/niche-tagged types whose payload views (`opt.ref match { p? => ... }`, `let p? = opt.ref else { ... }`) are valid ONLY while the enclosing optional/error-result retains its matched variant. Overwriting `opt = null` or `opt.ref.* = null` while `p: **u64` points into `opt`'s payload/niche MUST invalidate `p` with `E7303` / `E7403`.

## Root Cause Analysis

In `compiler/fcu_verify/src/provider.rs:1958-1971`:

```rust
pub fn type_is_enum(fcu: &Fcu, ty: TermId) -> bool {
    match fcu.pool.view(ty) {
        TermData::Nominal { decl, .. } => {
            if let Some(nh) = fcu.decls.nominals.get(decl.0) {
                matches!(nh.kind, DeclKind::Enum | DeclKind::SyntheticEnum)
            } else if let Some(meta) = fcu.decls.meta(decl) {
                matches!(meta.kind, DeclKind::Enum | DeclKind::SyntheticEnum)
            } else {
                false
            }
        }
        _ => false,
    }
}
```

Because `TermData::Optional(_)` and `TermData::ErrorResult { .. }` fall into `_ => false`, `state.nodes[nid].is_enum` is **`false`** for every `?T` and `!E T` local and parameter!
When `T` is `Copy`/non-`Drop` (such as `?*u64`, `?(usize, *u64)`, or `?fn() -> i32`), overwriting `opt = null;` (`AssignLocal`) or `opt.ref.* = null;` (`WritePtr`) neither enters the `is_enum` branch nor the `type_may_own_drop_resource` branch in `memory_effects.rs`!
For `?*u64`, `null` is represented as `0x0` in the pointer niche, so `opt = null` overwrites `opt` with `NULL`, and dereferencing the surviving payload pointer `p.*.*` immediately dereferences `0x0` -> **100%-safe `SIGSEGV` at `-O0` (`139`) and UB-induced garbage at `-O2` (`232`)**!

## Minimal Self-Contained Repros

### Repro 1 — `opt.ref match { p? => { opt = null; p.*.* } }` & `opt.ref.* = null;` (`O0=139 | O2=232`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w78_wave18/w78_2b_optional_overwrite_null_sigsegv.fl`:

```flurry
fn test_opt_ptr_niche_sigsegv() -> u64 {
    var x: u64 = 42u64;
    var opt: ?*u64 = x.ref;
    opt.ref match {
        p? => {
            opt = null;
            return p.*.*;
        },
        null => return 0u64,
    }
}

fn test_opt_writeptr_sigsegv() -> u64 {
    var x: u64 = 42u64;
    var opt: ?*u64 = x.ref;
    opt.ref match {
        p? => {
            opt.ref.* = null;
            return p.*.*;
        },
        null => return 0u64,
    }
}

fn main() -> i32 {
    return (test_opt_ptr_niche_sigsegv() + test_opt_writeptr_sigsegv()).as(i32);
}
```

### Repro 2 — `let p? = opt.ref else { return 0u64; }; opt = null; return p.*.*;` (`O0=139 | O2=232`)
Saved at `tmp/formals/deep-audit/round-84a05d05/w78_wave18/w78_2g_optional_let_else_sigsegv.fl`:
```flurry
fn main() -> i32 {
    var x: u64 = 42u64;
    var opt: ?*u64 = x.ref;
    let p? = opt.ref else { return 0u64; };
    opt = null;
    return p.*.*.as(i32);
}
```

## Exact Expected vs Actual Output

| Repro | Expected | Actual `check` | Actual `-O0` | Actual `-O2` |
|---|---|---:|---:|---:|
| `w78_2b_optional_overwrite_null_sigsegv.fl` | Reject `E7303`/`E7403` | **`0` (false accept)** | **`139` (`SIGSEGV`)** | **`232` (UB)** |
| `w78_2g_optional_let_else_sigsegv.fl` | Reject `E7303`/`E7403` | **`0` (false accept)** | **`139` (`SIGSEGV`)** | **`232` (UB)** |

## Formal Z3 Verification

Verified in `tmp/formals/deep-audit/round-84a05d05/w78_wave18/verify_w78_soundness.py`:
- `is_optional == True && type_is_enum_buggy == False` allows `opt_overwritten_null && !view_invalidated` (**SAT**).
- Including `TermData::Optional` and `TermData::ErrorResult` in `type_is_enum` makes `opt_overwritten_null && !view_invalidated` **UNSAT**.

## Recommended Fix

1. In `compiler/fcu_verify/src/provider.rs:1958-1971` (`type_is_enum`): return `true` for `TermData::Optional(_)`, `TermData::ErrorResult { errors, .. }` (when `!errors.is_empty()`), and `TermData::DeferredErrorResult { .. }` in addition to `DeclKind::Enum | DeclKind::SyntheticEnum`.
2. Ensure `memory_effects.rs` (coordinated with `issues/0248`) also invalidates layout/interior generations when an `Optional` or `ErrorResult` is overwritten inside a struct, `Array`, `Vec`, or through `WritePtr`/`AssignLocal`/`AssignPlace`.
3. Add regression tests asserting `E7303`/`E7403` on `opt.ref match { p? => { opt = null; p.*.* } }`, `opt.ref.* = null`, `let p? = opt.ref else { ... }`, and `!E T` equivalents.
