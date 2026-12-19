# Issue 0110: Second-Order Gap of Issue 0072 — Direct Struct Literal with Capturing Contextual Closure (`Holder { f: |x| x + base }`) Crashes LLVM Pre-Opt Verifier (`Invalid InsertValueInst operands!`)

- **Severity**: High (Valid safe Flurry program passes `luna check` and crashes LLVM backend verification; second-order gap in the Wave 3+4 fix for Issue `0072`)
- **Status**: Resolved — confirmed fixed on `dev@f165f6d4` (issue-closer audit vs. triage #486/#490). Originally: Open on `luna-s1-w34` (`sound/fixes@24530a89`)
- **Affected Subsystem**:
  - `compiler/fcu_elab/src/exprs.rs` (struct literal generic inference for `c: Type.vars.Closure` parameter on direct `Holder { f: ... }`)
  - `compiler/fcu_iir/src/lower.rs` / `compiler/fcu_iir/src/llvm_emit.rs` (field layout `{ ptr }` vs closure value `{ ptr, i32 }`)

## Authoritative Specification

- `docs/type/runtime-dependent-type.md` & `docs/traits/declarations.md`:
  - A generic struct parameterized by `c: Type.vars.Closure` (e.g. `struct Holder where c: Type.vars.Closure { f: %c fn(i32) -> i32 }`) may be constructed directly via struct literal syntax `Holder { f: |x: i32| -> i32 { x + base } }`, inferring `c` from the concrete closure argument's capture environment.

## Minimal Self-Contained Repro

File: `tmp/formals/deep-audit/round-84a05d05/w16_w34/0072_orig_holder_closure.fl`

```flurry
struct Holder where c: Type.vars.Closure {
    f: %c fn(i32) -> i32,
}

pub fn main() -> i32 {
    let base: i32 = 10;
    let h = Holder { f: |x: i32| -> i32 { x + base } };
    (h.f)(32)
}
```

## Expected vs Actual Output

- **Expected**: Compiles cleanly and exits with `42` at both `-O0` and `-O2` (just as the indirect generic constructor `make_holder(|x: i32| -> i32 { x + base })` does on `luna-s1-w34`).
- **Actual** (verified on `tmp/formals/deep-audit/luna-current` = `luna-s1-w34`, `--sysroot tmp/formals/deep-audit/library-s1-w34`):
  - `luna check`: **exit 0**
  - `luna build` (`--opt-level 0` and `--opt-level 2`): **exit 1** with LLVM pre-opt verifier ICE:
    ```text
    luna: error: CGU `pkg6_mod0_s0` direct LLVM-C emission failed: (emit-error sink "LLVM module verification failed (pre-opt): Invalid InsertValueInst operands!
      %agg_ins = insertvalue { ptr } undef, { ptr, i32 } %cap_ins, 0
    ")
    ```
  - Formal Z3 check in `tmp/formals/deep-audit/round-84a05d05/verify_w16_soundness.py` (T7 PASS).

## Root Cause Analysis

When constructing `Holder` through a generic helper function `fn make_holder(f: %c fn(i32) -> i32) -> Holder<c> where c: Type.vars.Closure { Holder<c> { f: f } }`, call-site generic inference unifies `c` with the concrete `ClosureContextValue([i32])` and monomorphizes `Holder<c>` to `{ { ptr, i32 } }`.
However, when constructing `Holder` directly with a struct literal `Holder { f: |x: i32| -> i32 { x + base } }`, struct literal elaboration does not bind/solve `Holder`'s `c: Type.vars.Closure` parameter from the capturing closure field value (leaving `Holder`'s lowered field type as the empty-context `{ ptr }` while the elaborated field value `%cap_ins` has concrete type `{ ptr, i32 }`), causing `insertvalue { ptr } undef, { ptr, i32 } %cap_ins, 0` to fail LLVM verification.

## Recommended Fix

Ensure direct struct literal elaboration (`Holder { f: ... }`) unifies omitted `c: Type.vars.Closure` generic parameters against the elaborated contextual-closure field types (emitting the specialized `Nominal { decl: Holder, args: [ClosureContextValue(...)] }` type) identically to generic function call argument inference.
