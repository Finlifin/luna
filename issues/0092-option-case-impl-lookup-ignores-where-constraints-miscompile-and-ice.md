# Issue 0092: `OptionCase` Impl Lookup Ignores `where` Constraints, Causing Silent Niche Miscompilation (`Some` → `null`) and LLVM Emission ICE

- **Severity**: Critical (Type-System Unsoundness, Silent Data Corruption, Backend ICE)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open (reproduced on `sound/fixes@5992ce01`, `luna-s1-w12`, `--sysroot tmp/formals/deep-audit/library-s1-w12`)
- **Affected Subsystem**:
  - `compiler/fcu/src/fcu.rs:406-495` (`Fcu::resolve_option_case_impl`, `Fcu::has_option_case_impl`)
  - `compiler/fcu_iir/src/llvm_emit.rs:1138-1174` (`has_option_case_in_env`)
- **Formal Z3 Proof**: `tmp/formals/deep-audit/round-84a05d05/verify_w11_soundness.py` (`0092-buggy` SAT / `0092-fixed` UNSAT)
- **Relation to `DR-0004`**: Orthogonal to `DR-0004` (which covers `OptionCase` lacking `unsafe trait` / `pure`). Even if `OptionCase` is made `unsafe trait`, conditional `impl OptionCase for Wrap<T> where T :- Marker` MUST NOT apply to `Wrap<i32>` when `i32` does not implement `Marker`.

## Authoritative `docs/` Citations

- `docs/type/qualified-types/optional-type.md` (L21, L91): `?T` may elide its tag via `OptionCase` only when `T` genuinely implements `OptionCase`; otherwise `?T` MUST use the tagged optional layout preserving distinct `some(v)` and `null` branches.
- `docs/traits/implementations.md`: A generic `impl Trait for Subject<T> where T :- Bound` applies to a concrete instantiation `Subject<U>` if and only if `U` satisfies every `where` / `requires` constraint on the `impl`.

## Root Cause Analysis

`Fcu::resolve_option_case_impl` (`compiler/fcu/src/fcu.rs:420-460`), `Fcu::has_option_case_impl` (`compiler/fcu/src/fcu.rs:487-495`), and `has_option_case_in_env` (`compiler/fcu_iir/src/llvm_emit.rs:1163-1172`) iterate over `impl_index.lookup_bucket(opt_tr, head)` and check **only** structural subject unification (`match_option_case_subject` / `match_option_case_subject_in_env`):

```rust
for impl_decl in bucket {
    if let Some(hdr) = self.decls.impls.get(impl_decl.0) {
        let mut subst = smallvec::SmallVec::<[TermId; 4]>::new();
        if match_option_case_subject(&self.pool, hdr.subject, ty, &mut subst) {
            return true; // NEVER checks hdr.constraints!
        }
    }
}
```

They completely ignore `hdr.constraints` (`where` / `requires` bounds on the `impl OptionCase`). Consequently, for `impl OptionCase for Wrap<T> where T :- Marker` and concrete type `Wrap<i32>` (where `i32` does NOT implement `Marker`):
1. `Type.size_of(?Wrap<i32>)` wrongly collapses to `Type.size_of(Wrap<i32>)` (niche layout applied despite unsatisfied `Marker` bound).
2. Codegen invokes the invalid `Wrap<i32>.option_case_is_some` / `option_case_null` instantiation:
   - If the method body does not call `Marker` methods, the wrong impl silently runs on `Wrap<i32>` — e.g. turning `let x: ?Wrap<i32> = Wrap<i32> { val: 42 };` into `null`!
   - If the method body calls `self.val.as(Marker).is_live()`, `luna check` falsely accepts the program (`rc=0`), and LLVM codegen crashes with `missing linked callee 0` because no `Marker` impl exists for `i32`!

## Minimal Self-Contained Repros

### Repro A: Silent Miscompilation Turning `Some(Wrap<i32>)` into `null` (`p4c_option_case_where_nonzero_null.fl`)

```flurry
use builtin.OptionCase;

pub trait Marker {}

pub struct Wrap where T {
    val: T,
}

impl OptionCase for Wrap<T>
where
    T: Type,
    requires T :- Marker,
{
    fn option_case_is_some(*self) -> bool {
        false
    }
    unsafe fn option_case_null() -> Self {
        builtin.mem.zeroed(Self)
    }
}

pub fn main() -> i32 {
    -- i32 does NOT implement Marker; ?Wrap<i32> MUST use tagged layout and match `w?` (42).
    let x: ?Wrap<i32> = Wrap<i32> { val: 42 };
    x match {
        w? => w.val,
        null => 99,
    }
}
```

### Repro B: Unsatisfied `Marker` Call Crashes LLVM Emission (`p4b_option_case_where_calls_trait_method.fl`)

```flurry
use builtin.OptionCase;

pub trait Marker {
    fn is_live(*self) -> bool;
}

pub struct Wrap where T {
    val: T,
}

impl OptionCase for Wrap<T>
where
    T: Type,
    requires T :- Marker,
{
    fn option_case_is_some(*self) -> bool {
        self.val.as(Marker).is_live()
    }
    unsafe fn option_case_null() -> Self {
        builtin.mem.zeroed(Self)
    }
}

pub fn main() -> i32 {
    let x: ?Wrap<i32> = Wrap<i32> { val: 42 };
    x match {
        w? => w.val,
        null => 99,
    }
}
```

## Exact Expected vs Actual Output

Commands run with `tmp/formals/deep-audit/luna-current --sysroot tmp/formals/deep-audit/library-s1-w12 --cache-dir tmp/formals/deep-audit/cache-s1-w12`:

- **Repro A (`p4c_option_case_where_nonzero_null.fl`)**:
  - **Expected**: `luna check` exits `0`; `Type.size_of(?Wrap<i32>) > Type.size_of(Wrap<i32>)`; O0 and O2 exit with **`42`**.
  - **Actual**: `luna check` exits `0`; `Type.size_of(?Wrap<i32>) == Type.size_of(Wrap<i32>)` (verified in `p4_option_case_ignores_where_bounds.fl`, `rc=12`); **O0 exits `99`**, **O2 exits `99`** (valid `Some(Wrap { val: 42 })` silently treated as `null`!).
- **Repro B (`p4b_option_case_where_calls_trait_method.fl`)**:
  - **Expected**: `luna check` exits `0`; `?Wrap<i32>` uses tagged layout without instantiating `Wrap<i32> :- OptionCase`; O0 and O2 build and exit **`42`**.
  - **Actual**: `luna check` exits `0`; `luna build --opt-level 0` and `--opt-level 2` BOTH crash with exit code `1`:
    ```text
    luna: error: CGU `pkg6_mod0_s0` direct LLVM-C emission failed: (emit-error sink "missing linked callee 0 in _FL3MP40_p4b_option_case_where_calls_trait_methodI4_WrapN19_option_case_is_someG1_ti32_Hdxbg4sa3x5nl36pkfey3gs2x5y4kpsl5")
    ```

## Recommended Fix

1. Verify every constraint in `hdr.constraints` (with `subst` / `pat_subst` applied) inside `Fcu::resolve_option_case_impl`, `Fcu::has_option_case_impl`, and `has_option_case_in_env` (using the same general trait-satisfaction solver used by `fcu_tyres`, rejecting candidates with unsatisfied or unprovable bounds).
2. Ensure layout queries (`semantic_pool::worlds` / `Type.size_of` / `Type.has_niche`), IIR callee registration (`fcu_iir/src/lower.rs:902`), and LLVM emission (`llvm_emit.rs`, `match_dag_emit.rs`) all share the exact same constraint-checked `OptionCase` predicate so layout and codegen never diverge.
